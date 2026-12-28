mod activity;
mod receipts;
use super::*;
pub(super) use activity::recover_gap;
use receipts::{Disposition, Receipt, lookup, submit, withdraw};
use sha2::{Digest, Sha256};
use std::sync::OnceLock;
use uuid::Uuid;
use v2::ContentBlock as Block;

#[derive(Default)]
pub(super) struct State {
    activity: activity::Activity,
    stops: Vec<Stop>,
    known_through: HashMap<String, u64>,
    commands: std::collections::VecDeque<Local>,
    pending: Vec<Pending>,
    done: HashMap<v2::IdempotencyKey, String>,
    seen: HashMap<String, Notice>,
    close_error: Option<Error>,
    running_at_close: Option<bool>,
}

#[derive(PartialEq)]
enum StopTarget {
    Turn(String),
    Compaction {
        operation: Option<u64>,
        command: Option<Uuid>,
    },
}

enum StopStage {
    Waiting(HashSet<Uuid>),
    Sent(Uuid),
}

struct Stop {
    branch: String,
    target: StopTarget,
    stage: StopStage,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StopRequest<'a> {
    #[serde(flatten)]
    target: Target<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    turn_id: Option<&'a str>,
}

struct Local {
    token: Uuid,
    name: String,
    words: String,
    compact: Option<ManualCompaction>,
    cancel: CancellationToken,
}

struct ManualCompaction {
    sent: Arc<OnceLock<bool>>,
    branch: String,
}

impl Local {
    fn cancel(&self) {
        if let Some(compact) = &self.compact
            && *compact.sent.get_or_init(|| false)
        {
            return;
        }
        self.cancel.cancel();
    }

    fn sent_compaction(&self, branch: &str) -> Option<Uuid> {
        let c = self.compact.as_ref()?;
        (c.branch == branch && c.sent.get() == Some(&true)).then_some(self.token)
    }
}

enum Notice {
    Released,
    Deleted(Option<String>),
}

struct Pending {
    token: Uuid,
    key: Option<v2::IdempotencyKey>,
    attempt: u32,
    blocks: Vec<Block>,
    replies: Vec<Responder>,
    done: CancellationToken,
    stage: Stage,
    cancelled: bool,
    sent: bool,
    redirected: bool,
    input: Option<Input>,
    withdraw_failed: Option<Error>,
}

#[derive(PartialEq)]
enum Origin {
    Inserted,
    Existing,
    Replacement,
}

struct Input {
    branch: String,
    id: String,
    origin: Origin,
    unchecked: bool,
}

struct Operation {
    id: Uuid,
    _cancel: tokio_util::sync::DropGuard,
}
enum Stage {
    Queued,
    Sending(Arc<OnceLock<bool>>, CancellationToken),
    Reading(Operation),
    Held,
    Retry(Uuid),
    Withdrawing(Operation),
}

impl Pending {
    fn queued_on(&self, branch: &str) -> bool {
        self.input
            .as_ref()
            .is_some_and(|input| input.branch == branch)
    }
    fn holds(&self, id: &str) -> bool {
        self.input.as_ref().is_some_and(|input| input.id == id)
    }
    fn sid(&self, session: &str) -> String {
        self.key.as_ref().map_or_else(
            || self.token.to_string(),
            |key| submission(session, key, self.attempt),
        )
    }
    fn cancel(&mut self) {
        self.cancelled = true;
        self.withdraw_failed = None;
        self.abort_preparation();
    }
    fn abort_preparation(&self) {
        if let Stage::Sending(sent, abort) = &self.stage
            && sent.set(false).is_ok()
        {
            abort.cancel();
        }
    }
    fn written(&self) -> bool {
        self.sent || matches!(&self.stage, Stage::Sending(sent, _) if sent.get() == Some(&true))
    }
    fn operation(&self) -> Option<Uuid> {
        match &self.stage {
            Stage::Sending(..) => Some(self.token),
            Stage::Reading(op) | Stage::Withdrawing(op) => Some(op.id),
            _ => None,
        }
    }
}

pub(crate) enum Action {
    Cancel(Uuid),
    Command(Uuid, Result<Option<String>, Error>, Option<u64>),
    Stopped(Uuid),
    Delivered(Uuid, Result<Delivery, Error>),
    Retry(Uuid),
}
pub(crate) enum Delivery {
    Found(Receipt),
    Rejected(Error),
    Redirect(String),
    Command(String, String),
    DeletedSlot,
    Aborted,
    Missing,
    Removed,
    FailedWithdrawal(Error, bool),
}

fn submission(id: &str, key: &v2::IdempotencyKey, n: u32) -> String {
    let hash = Sha256::new()
        .chain_update(b"dim-acp-v2-prompt\0")
        .chain_update((id.len() as u64).to_be_bytes())
        .chain_update(id)
        .chain_update(n.to_be_bytes())
        .chain_update(key.as_str())
        .finalize();
    uuid::Builder::from_custom_bytes(hash[..16].try_into().unwrap())
        .into_uuid()
        .to_string()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Target<'a> {
    session_id: &'a str,
    branch_id: &'a str,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionId<'a> {
    session_id: &'a str,
}

impl State {
    fn discard_compaction_stop(&mut self, branch: &str, expired: impl Fn(Option<u64>) -> bool) {
        self.stops.retain(|stop| {
            stop.branch != branch
                || matches!(stop.stage, StopStage::Sent(_))
                || match stop.target {
                    StopTarget::Turn(_) => true,
                    StopTarget::Compaction { operation, .. } => !expired(operation),
                }
        });
    }

    pub(super) fn observe_through(&mut self, branch: String, through: u64) {
        let known = self.known_through.entry(branch).or_default();
        *known = (*known).max(through);
    }

    fn command_cancelled(&self, local: &Local, closing: bool) -> bool {
        closing
            || local.cancel.is_cancelled()
            || self.stops.iter().any(|stop| {
                matches!(
                    stop.target,
                    StopTarget::Compaction { command: Some(id), .. } if id == local.token
                )
            })
    }

    fn compact_reply(&mut self, token: Uuid, through: Option<u64>) {
        self.stops.retain(|stop| {
            let StopTarget::Compaction { operation, command } = stop.target else {
                return true;
            };
            command != Some(token)
                || matches!(stop.stage, StopStage::Sent(_))
                || through.is_some_and(|end| operation.is_some_and(|id| id > end))
        });
    }

    fn next_stop<'a>(
        &'a mut self,
        session_id: &'a str,
        projection: &Projection,
    ) -> Option<(Uuid, StopRequest<'a>)> {
        let manual = self.activity.manual().or(self.activity.pending_manual);
        let cmd = self
            .commands
            .front()
            .and_then(|local| local.sent_compaction(&projection.branch));
        let mut stopping_command = false;
        self.stops.retain(|stop| {
            let StopTarget::Compaction { operation, command } = stop.target else {
                return true;
            };
            let local = cmd.is_some() && cmd == command;
            if matches!(stop.stage, StopStage::Sent(_)) {
                stopping_command |= local;
                return true;
            }
            if stop.branch != projection.branch || projection.turn.is_some() {
                return false;
            }
            operation.map_or(local, |id| Some(id) == manual)
        });
        let defer_compaction = stopping_command
            || manual.is_none()
            || self
                .known_through
                .get(&projection.branch)
                .is_some_and(|&end| end > projection.through);
        let stop = self.stops.iter_mut().find(|stop| match &stop.stage {
            StopStage::Sent(_) => false,
            _ if defer_compaction && matches!(stop.target, StopTarget::Compaction { .. }) => false,
            StopStage::Waiting(waiting) => !self.pending.iter().any(|p| {
                waiting.contains(&p.token)
                    && p.withdraw_failed.is_none()
                    && p.queued_on(&stop.branch)
            }),
        })?;
        let token = Uuid::new_v4();
        stop.stage = StopStage::Sent(token);
        let turn_id = match &mut stop.target {
            StopTarget::Turn(id) => Some(id.as_str()),
            StopTarget::Compaction { operation, command } => {
                *operation = manual;
                if let Some(local) = self.commands.front()
                    && *command == Some(local.token)
                {
                    local.cancel.cancel();
                }
                None
            }
        };
        Some((
            token,
            StopRequest {
                target: Target {
                    session_id,
                    branch_id: &stop.branch,
                },
                turn_id,
            },
        ))
    }

    fn lost(&mut self) {
        self.activity.pending_manual = None;
        for local in self.commands.drain(..) {
            local.cancel();
        }
        self.close_error = None;
        self.seen.clear();
        self.stops.retain(|stop| {
            matches!(stop.stage, StopStage::Waiting(_))
                && !matches!(
                    stop.target,
                    StopTarget::Compaction {
                        operation: None,
                        ..
                    }
                )
        });
        for p in &mut self.pending {
            if let Stage::Sending(sent, abort) = &p.stage {
                p.sent |= *sent.get_or_init(|| false);
                abort.cancel();
            }
            p.stage = if let Some(input) = &mut p.input {
                p.withdraw_failed = None;
                input.unchecked = true;
                Stage::Held
            } else {
                Stage::Queued
            };
        }
    }
    fn observe(&mut self, i: usize) -> Result<(), Error> {
        let p = &mut self.pending[i];
        let input = p.input.as_mut().unwrap();
        while let Some(notice) = self.seen.remove(&input.id) {
            match notice {
                Notice::Released => {
                    let id = input.id.clone();
                    return self.finish(i, Ok(id));
                }
                Notice::Deleted(Some(next)) => {
                    input.id = next;
                    input.origin = Origin::Replacement;
                    p.withdraw_failed = None;
                    p.stage = Stage::Held;
                }
                Notice::Deleted(None) if input.unchecked || input.origin != Origin::Inserted => {
                    input.unchecked = true;
                    if matches!(p.stage, Stage::Withdrawing(_) | Stage::Reading(_)) {
                        self.seen.insert(input.id.clone(), notice);
                    } else {
                        p.stage = Stage::Held;
                    }
                    return Ok(());
                }
                Notice::Deleted(None) => return self.finish(i, Err(Error::request_cancelled())),
            }
        }
        Ok(())
    }

    pub(super) fn event(&mut self, notice: &EventNotice) -> Result<(), Error> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let (id, notice) = match &notice.event.content {
            EventContent::Input(d) => {
                if let Some(sid) = &d.submission_id
                    && let Some(i) = self.pending.iter().position(|p| {
                        matches!(&p.stage, Stage::Sending(sent, _) if sent.get() == Some(&true))
                            && p.sid(&notice.session_id) == *sid
                    })
                {
                    self.bind(
                        i,
                        notice.branch_id.clone(),
                        notice.event.id.clone(),
                        Origin::Inserted,
                    )?;
                }
                return Ok(());
            }
            EventContent::InputApplied(d) => (&d.input_id, Notice::Released),
            EventContent::InputDeleted(d) => (&d.input_id, Notice::Deleted(d.replaced_by.clone())),
            _ => return Ok(()),
        };
        self.seen.entry(id.clone()).or_insert(notice);
        if let Some(i) = self.pending.iter().position(|p| p.holds(id)) {
            self.observe(i)?;
        }
        Ok(())
    }
    fn bind(&mut self, i: usize, branch: String, id: String, origin: Origin) -> Result<(), Error> {
        let p = &mut self.pending[i];
        if !p.holds(&id) {
            p.withdraw_failed = None;
        }
        p.input = Some(Input {
            branch,
            id,
            origin,
            unchecked: false,
        });
        p.stage = Stage::Held;
        self.observe(i)
    }
    fn finish(&mut self, i: usize, result: Result<String, Error>) -> Result<(), Error> {
        let p = self.pending.remove(i);
        p.done.cancel();
        if self.pending.is_empty() {
            self.seen.clear();
        }
        if let (Ok(mid), Some(key)) = (&result, p.key) {
            self.done.insert(key, mid.clone());
        }
        for reply in p.replies {
            reply.respond_with_result(result.clone().map(v2::PromptResponse::new))?;
        }
        Ok(())
    }
    pub(super) fn abandon(&mut self) -> Result<(), Error> {
        for local in self.commands.drain(..) {
            local.cancel();
        }
        while let Some(p) = self.pending.first() {
            p.abort_preparation();
            let error = if !p.written() && p.input.is_none() && p.key.is_none() && p.cancelled {
                Error::request_cancelled()
            } else {
                rpc::unavailable()
            };
            self.finish(0, Err(error))?;
        }
        Ok(())
    }
    pub(super) fn close(&mut self) {
        self.close_error = None;
        self.cancel_pending();
    }
    fn cancel_pending(&mut self) {
        for p in &mut self.pending {
            p.cancel();
        }
        for local in &self.commands {
            local.cancel();
        }
    }
}

impl Session {
    pub(super) fn cancel_v2(&mut self) {
        let v = &mut self.v2;
        let branch = &self.projection.branch;
        v.cancel_pending();
        let target = if let Some(turn) = &self.projection.turn {
            StopTarget::Turn(turn.clone())
        } else {
            let running = v.activity.manual();
            let command = v
                .commands
                .front()
                .and_then(|local| local.sent_compaction(branch));
            if command.is_none() && running.is_none() {
                return;
            }
            StopTarget::Compaction {
                operation: running.or(v.activity.pending_manual),
                command,
            }
        };
        let waiting = v
            .pending
            .iter()
            .filter(|p| p.queued_on(branch))
            .map(|p| p.token)
            .collect();
        for stop in v.stops.iter_mut().filter(|s| s.branch == *branch) {
            use StopTarget::Compaction;
            if matches!(stop.stage, StopStage::Waiting(_))
                && (stop.target == target
                    || matches!(
                        (&stop.target, &target),
                        (Compaction { .. }, Compaction { .. })
                    ))
            {
                stop.target = target;
                stop.stage = StopStage::Waiting(waiting);
                return;
            }
            match (&stop.target, &target) {
                (
                    Compaction { operation, command },
                    Compaction {
                        operation: selected,
                        command: local,
                    },
                ) => {
                    if selected.is_some() && operation == selected
                        || selected.is_none() && command == local
                    {
                        return;
                    }
                }
                (a, b) if a == b => return,
                _ => {}
            }
        }
        v.stops.push(Stop {
            branch: branch.clone(),
            target,
            stage: StopStage::Waiting(waiting),
        });
    }

    pub(super) fn closed_v2(&mut self) -> Result<Option<v2::SessionUpdate>, Error> {
        let running = self
            .v2
            .running_at_close
            .take()
            .unwrap_or_else(|| self.active_v2());
        self.v2.abandon()?;
        self.projection.turn = None;
        self.v2.activity.compacting.clear();
        Ok(if running {
            self.snapshot(Some(v2::StopReason::Cancelled))
        } else {
            None
        })
    }

    pub(super) fn reopen_v2(&mut self) -> Option<v2::SessionUpdate> {
        self.v2.running_at_close = None;
        self.snapshot(None)
    }

    pub(super) fn disconnected_v2(&mut self, closing: bool) -> Option<v2::SessionUpdate> {
        let command = self
            .v2
            .commands
            .front()
            .map(|local| self.v2.command_cancelled(local, closing));
        self.v2.lost();
        let reason = if command? {
            v2::StopReason::Cancelled
        } else {
            activity::failure("App Server disconnected", false)
        };
        self.settle_v2(reason)
    }
}

impl Gateway {
    pub(super) fn prompt_v2(
        &mut self,
        r: v2::PromptRequest,
        reply: Responder,
    ) -> Result<(), Error> {
        let id = r.session_id.to_string();
        let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) else {
            return reply.respond_with_error(self.missing(id));
        };
        if s.removing {
            return reply.respond_with_error(self.missing(id));
        }
        if r.prompt.is_empty() {
            return reply.respond_with_error(Error::invalid_params());
        }
        let key = r.idempotency_key;
        if let Some(mid) = key.as_ref().and_then(|key| s.v2.done.get(key)) {
            return reply.respond(v2::PromptResponse::new(mid.clone()));
        }
        let cancel = reply.cancellation();
        let mut previous =
            s.v2.pending
                .iter_mut()
                .rev()
                .find(|p| key.is_some() && p.key == key);
        if let Some(p) = previous.as_deref_mut() {
            if !p.cancelled && p.replies.iter().any(|r| r.cancellation().is_cancelled()) {
                p.cancel();
            }
            if matches!(p.stage, Stage::Retry(_)) {
                p.stage = Stage::Held;
            }
        }
        let (token, done) = if let Some(p) = previous.filter(|p| !p.cancelled) {
            p.replies.push(reply);
            (p.token, p.done.clone())
        } else {
            let token = Uuid::new_v4();
            let done = CancellationToken::new();
            s.v2.pending.push(Pending {
                token,
                key,
                attempt: 0,
                blocks: r.prompt,
                replies: vec![reply],
                done: done.clone(),
                cancelled: false,
                sent: false,
                redirected: false,
                input: None,
                withdraw_failed: None,
                stage: Stage::Queued,
            });
            (token, done)
        };
        let incoming = self.incoming.clone();
        let rpc = self.rpc.clone();
        let session = id.clone();
        let stop = self.work_stop.clone();
        self.tasks.spawn(async move {
            tokio::select! {
                _=stop.cancelled()=>{},
                _=done.cancelled()=>{},
                _=cancel.cancelled()=>{
                    let work = Work::PromptV2(session, Action::Cancel(token));
                    let item = Incoming::Work(rpc.generation(), Box::new(work));
                    let _ = incoming.send(item).await;
                }
            }
        });
        self.drive_v2(id)
    }
    fn start_command(&mut self, id: String) {
        let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) else {
            return;
        };
        let Some(local) = s.v2.commands.front_mut() else {
            return;
        };
        let server_compact = local.name == "compact"
            && local.words.is_empty()
            && s.config.methods.contains("session.context.compact");
        local.compact = server_compact.then(|| ManualCompaction {
            sent: Arc::default(),
            branch: s.projection.branch.clone(),
        });
        let sent = local.compact.as_ref().map(|c| c.sent.clone());
        let (token, name, words, cancel) = (
            local.token,
            local.name.clone(),
            local.words.clone(),
            local.cancel.clone(),
        );
        let config = s.config.clone();
        let branch = s.projection.branch.clone();
        let rpc = self.rpc.clone();
        self.spawn(async move {
            let (result, through) = if let Some(sent) = sent {
                #[cfg(feature = "testing")]
                crate::lookup_gate::pause(&format!("compact:{id}")).await;
                if !cancel.is_cancelled() && sent.set(true).is_ok() {
                    match crate::commands::compact(&rpc, &id, &branch).await {
                        Ok(end) => (Ok(None), end),
                        Err(error) => (Err(error), None),
                    }
                } else {
                    (Err(Error::request_cancelled()), None)
                }
            } else {
                let result = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => Err(Error::request_cancelled()),
                    result = crate::commands::run(
                        &rpc, &id, &branch, &config, &name, &words, &cancel
                    ) => result,
                };
                (result, None)
            };
            Work::PromptV2(id, Action::Command(token, result, through))
        });
    }

    pub(super) fn drive_v2(&mut self, id: String) -> Result<(), Error> {
        'drive: loop {
            let rpc = self.rpc.clone();
            let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) else {
                return Ok(());
            };
            if s.recovery.is_some() || !rpc.ready() {
                return Ok(());
            }
            let v = &mut s.v2;
            for i in (0..v.pending.len()).rev() {
                let (prior, rest) = v.pending.split_at_mut(i);
                let p = &mut rest[0];
                let cancelled = p.cancelled;
                let mut job = None;
                match p.stage {
                    Stage::Queued => {
                        if let Some(mid) = p.key.as_ref().and_then(|key| v.done.get(key)) {
                            v.finish(i, Ok(mid.clone()))?;
                            continue 'drive;
                        }
                        if !cancelled || p.key.is_some() && prior.iter().any(|q| q.key == p.key) {
                            continue;
                        }
                        if !p.sent && p.key.is_none() {
                            v.finish(i, Err(Error::request_cancelled()))?;
                            continue 'drive;
                        }
                    }
                    Stage::Held | Stage::Retry(_) if cancelled && p.withdraw_failed.is_none() => {
                        let input = p.input.as_ref().unwrap();
                        job = Some((input.branch.clone(), input.id.clone()));
                    }
                    Stage::Held if p.input.as_ref().unwrap().unchecked => {}
                    _ => continue,
                }
                let token = Uuid::new_v4();
                let done = CancellationToken::new();
                let op = Operation {
                    id: token,
                    _cancel: done.clone().drop_guard(),
                };
                let sid = p.sid(&id);
                p.stage = if job.is_some() {
                    Stage::Withdrawing(op)
                } else {
                    Stage::Reading(op)
                };
                let session = id.clone();
                self.spawn(async move {
                    let work = async {
                        match job {
                            Some((branch, input)) => {
                                withdraw(&rpc, &session, &sid, &branch, &input).await
                            }
                            None => lookup(&rpc, &session, &sid).await,
                        }
                    };
                    let result = tokio::select! {
                        biased;
                        _ = done.cancelled() => Ok(Delivery::Aborted),
                        result = work => result,
                    };
                    Work::PromptV2(session, Action::Delivered(token, result))
                });
                continue 'drive;
            }
            if s.removing
                && self.closing[&id].stage == CloseStage::Waiting
                && v.pending.iter().all(|p| p.operation().is_none())
            {
                if let Some(error) = v
                    .close_error
                    .take()
                    .or_else(|| v.pending.iter().find_map(|p| p.withdraw_failed.clone()))
                {
                    self.finish_close(&id, Err(error))?;
                    continue;
                }
                if v.pending.is_empty() {
                    let close = self.closing.get_mut(&id).unwrap();
                    s.v2.running_at_close = Some(s.active_v2());
                    close.stage = CloseStage::Sent;
                    let method = close.method;
                    let approvals = s.approvals.clone();
                    let detach = self.mcp.release(&id);
                    let args = encode_native(SessionId { session_id: &id })?;
                    let session = id.clone();
                    self.spawn(async move {
                        approvals.close();
                        tokio::join!(approvals.wait(), detach);
                        let result = rpc.call(method, args).await;
                        Work::Closed {
                            id: session,
                            result,
                        }
                    });
                    continue;
                }
            }
            if let Some((token, request)) = v.next_stop(&id, &s.projection) {
                let args = encode_native(request)?;
                let session = id.clone();
                self.spawn(async move {
                    let _ = rpc.call("session.stop", args).await;
                    Work::PromptV2(session, Action::Stopped(token))
                });
                continue;
            }
            if !v.stops.is_empty() || s.removing {
                return Ok(());
            }
            let Some(i) = v
                .pending
                .iter()
                .position(|p| p.input.is_none() && (!p.cancelled || p.operation().is_some()))
            else {
                return Ok(());
            };
            let (prior, rest) = v.pending.split_at_mut(i);
            let p = &mut rest[0];
            if !matches!(p.stage, Stage::Queued)
                || p.cancelled
                || p.key.is_some() && prior.iter().any(|q| q.key == p.key)
            {
                return Ok(());
            }
            let token = p.token;
            let sid = p.sid(&id);
            let check = p.key.is_some() || p.sent;
            let redirected = p.redirected;
            let blocks = p.blocks.clone();
            let branch = s.projection.branch.clone();
            let config = s.config.clone();
            let abort = CancellationToken::new();
            let sent = Arc::new(OnceLock::new());
            p.stage = Stage::Sending(sent.clone(), abort.clone());
            let managed = self.managed();
            let mcp = self.mcp.clone();
            self.spawn(async move {
                let result = async {
                    if check {
                        let found = receipts::lookup_after_reload(&rpc, &id, &sid).await?;
                        if !matches!(found, Delivery::Missing) || abort.is_cancelled() {
                            return Ok(found);
                        }
                        #[cfg(feature = "testing")]
                        crate::lookup_gate::pause(&id).await;
                    }
                    if let [Block::Text(t)] = blocks.as_slice()
                        && let Some((name, words)) = crate::commands::parse_text(&t.text)
                    {
                        return Ok(Delivery::Command(name.into(), words.into()));
                    }
                    let prepare = async {
                        mcp.ensure(&id).await?;
                        if let Some(model) = config.model {
                            crate::auth::ensure(&rpc, &model.provider_id, &managed).await?;
                        }
                        let parts = crate::content::parse_v2(
                            blocks,
                            config.methods.contains("attachment.put"),
                        )?;
                        crate::content::upload(
                            &rpc,
                            &id,
                            parts,
                            config.methods.contains("session.sources"),
                        )
                        .await
                    };
                    let user = tokio::select! {
                        biased;
                        _ = abort.cancelled() => return Ok(Delivery::Aborted),
                        user = prepare => match user {
                            Ok(user) => user,
                            Err(e) => return Ok(Delivery::Rejected(e)),
                        },
                    };

                    submit(&rpc, &id, &sid, &branch, user, &sent, redirected).await
                }
                .await;
                Work::PromptV2(id, Action::Delivered(token, result))
            });
            return Ok(());
        }
    }
    pub(super) fn action_v2(&mut self, id: String, action: Action) -> Result<(), Error> {
        let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) else {
            return Ok(());
        };
        if s.recovery.is_some() && !matches!(action, Action::Cancel(_)) {
            return Ok(());
        }
        let v = &mut s.v2;
        let notify = |update| {
            self.outbox.notify(
                &self.cx,
                "session/update",
                encode_native(v2::UpdateSessionNotification::new(id.clone(), update))?,
            )
        };

        match action {
            Action::Command(token, result, through) => {
                if v.commands.front().is_none_or(|local| local.token != token) {
                    return Ok(());
                }
                let local = v.commands.pop_front().unwrap();
                let sent = local
                    .compact
                    .as_ref()
                    .filter(|c| c.sent.get() == Some(&true));
                let mut output = None;
                let reason = if sent.is_none() && local.cancel.is_cancelled() {
                    v2::StopReason::Cancelled
                } else {
                    match result {
                        Ok(message) => {
                            output = message.map(|text| {
                                v2::SessionUpdate::AgentMessage(
                                    v2::AgentMessage::new(Uuid::new_v4().to_string())
                                        .content(vec![Block::Text(v2::TextContent::new(text))]),
                                )
                            });
                            v2::StopReason::EndTurn
                        }
                        Err(e)
                            if local.name == "compact"
                                && match e.data.as_ref().and_then(|d| d["nativeAppError"].as_str())
                                {
                                    Some("compaction_cancelled" | "session_closed") => true,
                                    Some("compaction_failed") => false,
                                    _ => sent.is_some() && v.command_cancelled(&local, s.removing),
                                } =>
                        {
                            v2::StopReason::Cancelled
                        }
                        Err(e) => activity::failure(&e.message, false),
                    }
                };
                if let Some(compact) = sent {
                    if let Some(end) = through {
                        v.observe_through(compact.branch.clone(), end);
                    }
                    v.compact_reply(token, through);
                }
                let idle = s.settle_v2(reason);
                for update in output.into_iter().chain(idle) {
                    self.update_v2(&id, update)?;
                }
                self.start_command(id.clone());
            }
            Action::Cancel(token) => {
                if let Some(p) = v.pending.iter_mut().find(|p| p.token == token) {
                    p.cancel()
                }
            }
            Action::Stopped(token) => {
                v.stops
                    .retain(|stop| !matches!(stop.stage, StopStage::Sent(id) if id == token));
            }
            Action::Retry(op) => {
                if let Some(p) = v
                    .pending
                    .iter_mut()
                    .find(|p| matches!(p.stage, Stage::Retry(t) if t == op))
                {
                    p.stage = Stage::Held;
                }
            }
            Action::Delivered(op, result) => {
                let Some(i) = v.pending.iter().position(|p| p.operation() == Some(op)) else {
                    return Ok(());
                };
                let p = &mut v.pending[i];
                p.sent = p.written();
                let cancelled = p.cancelled;
                match result {
                    Err(e) | Ok(Delivery::Rejected(e)) if !degradable(&e) => return Ok(()),
                    Ok(Delivery::Rejected(e)) => v.finish(i, Err(e))?,
                    Ok(Delivery::Aborted) => p.stage = Stage::Queued,
                    Ok(Delivery::Redirect(_)) if cancelled => {
                        v.finish(i, Err(Error::request_cancelled()))?
                    }
                    Ok(Delivery::Command(..)) if cancelled => p.stage = Stage::Queued,
                    Ok(Delivery::Command(name, words)) => {
                        let token = p.token;
                        let local = Local {
                            compact: None,
                            token,
                            name,
                            words,
                            cancel: CancellationToken::new(),
                        };
                        let mid = local.token.to_string();
                        let update = v2::SessionUpdate::UserMessage(
                            v2::UserMessage::new(mid.clone())
                                .content(std::mem::take(&mut v.pending[i].blocks)),
                        );
                        notify(update)?;
                        v.finish(i, Ok(mid))?;
                        let active = s.active_v2();
                        s.v2.commands.push_back(local);
                        let first = s.v2.commands.len() == 1;
                        if !active && let Some(update) = s.snapshot(None) {
                            self.update_v2(&id, update)?;
                        }
                        if first {
                            self.start_command(id.clone());
                        }
                        return self.drive_v2(id);
                    }
                    Ok(Delivery::Redirect(branch)) => {
                        p.stage = Stage::Queued;
                        p.redirected = true;
                        p.sent = false;
                        if branch != s.projection.branch {
                            if let Some(update) = s.switch_v2() {
                                notify(update)?;
                            }
                            s.projection.enter_branch(branch);
                            s.projection.through = 0;
                        }
                    }

                    Ok(Delivery::Removed) => v.finish(i, Err(Error::request_cancelled()))?,
                    Ok(Delivery::DeletedSlot) if !cancelled && p.key.is_some() => {
                        p.sent = false;
                        p.attempt += 1;
                        p.stage = Stage::Queued;
                    }
                    Ok(Delivery::DeletedSlot) => v.finish(i, Err(Error::request_cancelled()))?,
                    Ok(Delivery::Found(r)) => {
                        let mid = r.input().to_owned();
                        match r.state {
                            Some(Disposition::Deleted)
                                if !p.sent && p.input.is_none() && p.key.is_some() =>
                            {
                                p.attempt += 1;
                                p.stage = Stage::Queued;
                            }
                            Some(Disposition::Deleted) => {
                                v.finish(i, Err(Error::request_cancelled()))?
                            }
                            Some(Disposition::Released) => {
                                if r.branch_id == s.projection.branch {
                                    let unseen =
                                        (p.sent || p.input.is_some()) && !v.seen.contains_key(&mid);
                                    if unseen
                                        && r.replaced_by.is_none()
                                        && v.activity.echoed.insert(mid.clone())
                                    {
                                        notify(v2::SessionUpdate::UserMessage(
                                            v2::UserMessage::new(mid.clone())
                                                .content(std::mem::take(&mut p.blocks)),
                                        ))?;
                                    }
                                    v.discard_compaction_stop(&r.branch_id, |operation| {
                                        unseen
                                            || r.event.sequence
                                                > operation.unwrap_or(s.projection.through)
                                    });
                                }
                                v.finish(i, Ok(mid))?;
                            }
                            _ => {
                                let origin = if r.replaced_by.is_some() {
                                    Origin::Replacement
                                } else if r.inserted {
                                    Origin::Inserted
                                } else {
                                    Origin::Existing
                                };
                                v.bind(i, r.branch_id, mid, origin)?
                            }
                        }
                    }
                    Ok(Delivery::Missing) if p.input.is_none() && !p.sent => {
                        v.finish(i, Err(Error::request_cancelled()))?
                    }
                    Ok(Delivery::FailedWithdrawal(e, unchecked)) => {
                        p.withdraw_failed = Some(e);
                        let input = p.input.as_mut().unwrap();
                        input.unchecked = unchecked || v.seen.contains_key(&input.id);
                        p.stage = Stage::Held;
                        if input.unchecked {
                            self.retry_read(id.clone(), i);
                        }
                    }
                    Err(_) | Ok(Delivery::Missing) if p.input.is_some() => {
                        p.input.as_mut().unwrap().unchecked = true;
                        p.stage = Stage::Held;
                        if !cancelled || p.withdraw_failed.is_some() {
                            self.retry_read(id.clone(), i);
                        }
                    }
                    other => {
                        let e = match other {
                            Err(e) if !p.sent => e,
                            _ => submission_unknown(&id, &p.sid(&id)),
                        };
                        if s.removing {
                            v.close_error = Some(e.clone());
                        }
                        v.finish(i, Err(e))?;
                    }
                }
            }
        }
        self.drive_v2(id)
    }
    fn retry_read(&mut self, id: String, i: usize) {
        let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) else {
            unreachable!()
        };
        let op = Uuid::new_v4();
        s.v2.pending[i].stage = Stage::Retry(op);
        self.spawn(async move {
            tokio::time::sleep(RETRY).await;
            Work::PromptV2(id, Action::Retry(op))
        });
    }
}
