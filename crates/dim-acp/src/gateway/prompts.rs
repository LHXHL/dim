mod activity;
use super::*;
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::time::Instant;
use uuid::Uuid;
use v2::ContentBlock as Block;

#[derive(Default)]
pub(super) struct State {
    pub(super) activity: activity::Activity,
    commands: std::collections::VecDeque<Local>,
    pending: Vec<Pending>,
    keys: HashMap<v2::IdempotencyKey, KeyState>,
    submitted: HashSet<String>,
    stop: Stop,
}
enum KeyState {
    Inserted(String),
    NextAttempt(u32),
}
#[derive(Default, PartialEq)]
enum Stop {
    #[default]
    None,
    Withdraw,
    Sent,
    Repeat,
    Returned,
}

struct Local {
    token: Uuid,
    name: String,
    words: String,
    cancel: CancellationToken,
}

#[derive(Default)]
enum Withdrawal {
    #[default]
    Initial,
    Retry,
    Failed(Error),
}

struct Pending {
    token: Uuid,
    key: Option<v2::IdempotencyKey>,
    attempt: u32,
    submission: String,
    blocks: Vec<Block>,
    replies: Vec<Responder>,
    cancelled: CancellationToken,
    done: CancellationToken,
    input: Option<(String, String)>,
    withdrawal: Withdrawal,
    stop_on_release: bool,
    stage: Stage,
    early: HashMap<String, bool>,
    redirected: bool,
    destination: Option<String>,
}
impl Pending {
    fn recovering(&self) -> bool {
        matches!(
            self.stage,
            Stage::Checking(Check::Recover(_) | Check::Reconcile)
                | Stage::Reading(Check::Recover(_) | Check::Reconcile)
        )
    }
    fn holds(&self, input: &str) -> bool {
        self.input.as_ref().is_some_and(|(_, id)| id == input)
    }
}

enum Stage {
    Queued,
    Checking(Check),
    Reading(Check),
    Waiting,
    Sending(Arc<AtomicBool>),
    Held,
    Withdrawing,
}
#[derive(Clone, Copy, PartialEq)]
enum Check {
    Cold,
    Redirect,
    Existing,
    Confirm,
    Reconcile,
    Disconnected,
    Recover(Option<Instant>),
}
pub(crate) enum Action {
    Cancel(Uuid),
    Command(Uuid, Result<Option<String>, Error>),
    Stopped(Result<Value, Error>),
    Checked(Uuid, Result<Receipt, Error>),
    Submitted(Uuid, String, Result<Box<Submitted>, Error>),
    Withdrawn(Uuid, Result<bool, Error>),
}
pub(crate) enum Receipt {
    Free(u32, String, Option<String>),
    Pending(u32, String, String, String, Option<Error>),
    Applied(String, String, Option<Result<Box<TurnRead>, Error>>),
    Deleted,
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
pub(super) struct Target<'a> {
    pub(super) session_id: &'a str,
    pub(super) branch_id: &'a str,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Lookup<'a> {
    #[serde(flatten)]
    target: Target<'a>,
    submission_id: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ReceiptQuery<'a> {
    #[serde(flatten)]
    lookup: Lookup<'a>,
    include_ended: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Page<'a> {
    #[serde(flatten)]
    target: Target<'a>,
    after: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    through: Option<u64>,
}

pub(super) async fn forward(
    rpc: &Rpc,
    id: &str,
    branch: &str,
    after: u64,
    through: Option<u64>,
) -> Result<(dim_client::wire::History, Option<u64>), Error> {
    Page {
        target: Target {
            session_id: id,
            branch_id: branch,
        },
        after,
        through,
    }
    .read(rpc)
    .await
}

enum InputEnd {
    Applied(u64),
    Deleted,
}

impl Page<'_> {
    async fn terminal(mut self, rpc: &Rpc, input: &str) -> Result<Option<InputEnd>, Error> {
        loop {
            let (page, next) = self.read(rpc).await?;
            for raw in page.events {
                match decode_native::<Event>(raw)?.content {
                    EventContent::InputApplied(d) if d.input_id == input => {
                        return Ok(Some(InputEnd::Applied(page.through)));
                    }
                    EventContent::InputDeleted(d) if d.input_id == input => {
                        return Ok(Some(InputEnd::Deleted));
                    }
                    _ => {}
                }
            }
            let Some(after) = next else { return Ok(None) };
            self.after = after;
            self.through = Some(page.through);
        }
    }

    async fn read(&self, rpc: &Rpc) -> Result<(dim_client::wire::History, Option<u64>), Error> {
        let args = encode_native(self)?;
        let page: dim_client::wire::History =
            if rpc.supports("session.history.display") && rpc.supports("session.history.detail") {
                rpc.typed::<DisplayPage>("session.history.display", args)
                    .await?
                    .into()
            } else {
                rpc.typed("session.history", args).await?
            };
        let next = page.next(self.after, self.through).map_err(cursor_error)?;
        Ok((page, next))
    }
}

pub(super) async fn recover_compactions(
    rpc: &Rpc,
    session_id: &str,
    prepared: &mut Prepared,
    (mut after, mut outstanding): (u64, HashSet<u64>),
    same_instance: bool,
) -> Result<HashSet<u64>, Error> {
    let child = prepared.history.last_mut().expect("a history window");
    let start = |event: &Event| match &event.content {
        EventContent::Compaction(end) => end.start,
        EventContent::CompactionSummary(end) => end.start,
        _ => None,
    };
    for sequence in child.events.iter().filter_map(start) {
        outstanding.remove(&sequence);
    }
    let original = child.events.len();
    while !outstanding.is_empty() && after < prepared.through {
        let (page, next) = Page {
            target: Target {
                session_id,
                branch_id: &prepared.branch,
            },
            after,
            through: Some(prepared.through),
        }
        .read(rpc)
        .await?;
        for raw in page.events {
            let event = decode_native::<Event>(raw)?;
            if start(&event).is_some_and(|sequence| outstanding.remove(&sequence)) {
                child.events.push(event);
            }
        }
        let Some(next) = next else { break };
        after = next;
    }
    if original != child.events.len() {
        child.events.sort_by_key(|event| event.sequence);
    }
    if same_instance {
        outstanding.clear();
    }
    Ok(outstanding)
}

async fn lookup(
    rpc: &Rpc,
    id: &str,
    mut sid: String,
    key: Option<v2::IdempotencyKey>,
    mut n: u32,
    check: Check,
    destination: Option<String>,
) -> Result<Receipt, Error> {
    #[derive(Deserialize)]
    #[serde(tag = "status", rename_all = "lowercase")]
    enum Found {
        Accepted { event: Box<Event> },
        Unknown,
    }
    let generation = rpc.generation();
    'retry: loop {
        if rpc.generation() != generation {
            return Err(rpc::unavailable());
        }
        let tree: dim_client::wire::BranchDirectory = rpc
            .typed(
                "session.branches",
                encode_native(SessionId { session_id: id })?,
            )
            .await?;
        'slot: loop {
            for line in &tree.branches {
                let branch = &line.branch_id;
                let target = || Target {
                    session_id: id,
                    branch_id: branch,
                };
                let query = Lookup {
                    target: target(),
                    submission_id: &sid,
                };
                let Found::Accepted { event } = rpc
                    .typed(
                        "session.input_lookup",
                        encode_native(ReceiptQuery {
                            lookup: query,
                            include_ended: true,
                        })?,
                    )
                    .await?
                else {
                    continue;
                };
                let history = Page {
                    target: target(),
                    after: event.sequence,
                    through: None,
                };
                match history.terminal(rpc, &event.id).await {
                    Ok(Some(InputEnd::Applied(through))) => {
                        let turn = if matches!(check, Check::Recover(_) | Check::Reconcile) {
                            #[derive(Serialize)]
                            #[serde(rename_all = "camelCase")]
                            struct ByInput<'a> {
                                #[serde(flatten)]
                                target: Target<'a>,
                                input_id: &'a str,
                                through: u64,
                            }
                            let args = encode_native(ByInput {
                                target: target(),
                                input_id: &event.id,
                                through,
                            })?;
                            Some(rpc.typed("session.turn.get", args).await)
                        } else {
                            None
                        };
                        return Ok(Receipt::Applied(branch.clone(), event.id, turn));
                    }
                    Ok(Some(InputEnd::Deleted)) => {
                        let Some(key) = key.as_ref().filter(|_| check == Check::Cold) else {
                            return Ok(Receipt::Deleted);
                        };
                        n += 1;
                        sid = submission(id, key, n);
                        continue 'slot;
                    }
                    pending => {
                        return Ok(Receipt::Pending(
                            n,
                            sid,
                            branch.clone(),
                            event.id,
                            pending.err(),
                        ));
                    }
                }
            }
            if matches!(check, Check::Recover(_))
                && tree.branches.iter().any(|line| {
                    Some(&line.branch_id) == destination.as_ref() && line.state == "ended"
                })
            {
                return Ok(Receipt::Free(n, sid, tree.default_branch_id));
            }
            match check {
                Check::Recover(Some(deadline)) if Instant::now() + RETRY < deadline => {
                    tokio::time::sleep(RETRY).await;
                    continue 'retry;
                }
                Check::Recover(Some(_)) | Check::Existing | Check::Reconcile | Check::Confirm => {
                    return Err(submission_unknown(id, &sid));
                }
                _ => return Ok(Receipt::Free(n, sid, tree.default_branch_id)),
            }
        }
    }
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SessionId<'a> {
    pub(super) session_id: &'a str,
}

impl State {
    fn lost(&mut self, closing: bool) {
        self.activity.recovered_ends.clear();
        for local in self.commands.drain(..) {
            local.cancel.cancel();
        }
        if closing {
            self.closed();
        } else if matches!(self.stop, Stop::Sent | Stop::Repeat) {
            self.stop = Stop::Withdraw;
        }
        for p in &mut self.pending {
            p.stage = match &p.stage {
                Stage::Sending(claimed) if !claimed.swap(true, Ordering::AcqRel) => Stage::Queued,
                Stage::Sending(_) => Stage::Checking(Check::Disconnected),
                _ if p.input.is_some() => Stage::Checking(Check::Reconcile),
                Stage::Reading(check) => Stage::Checking(*check),
                _ => continue,
            };
        }
    }
    pub(super) fn restore(&mut self, same: bool, deadline: Instant) {
        for p in &mut self.pending {
            if matches!(
                p.stage,
                Stage::Checking(Check::Disconnected | Check::Recover(Some(_)))
            ) {
                p.stage = Stage::Checking(Check::Recover(same.then_some(deadline)));
            }
        }
    }
    fn next_slot(&self, key: Option<&v2::IdempotencyKey>) -> (u32, Stage) {
        match key.and_then(|k| self.keys.get(k)) {
            Some(KeyState::NextAttempt(n)) => (*n, Stage::Checking(Check::Cold)),
            None if key.is_some() => (0, Stage::Checking(Check::Cold)),
            _ => (0, Stage::Queued),
        }
    }
    pub(super) fn closed(&mut self) {
        for p in &mut self.pending {
            p.withdrawal = Withdrawal::Initial;
            p.stop_on_release = false;
            p.cancelled = CancellationToken::new();
        }
        self.stop = Stop::None;
    }
    fn bind(&mut self, i: usize, branch: String, input: String) -> Result<(), Error> {
        let p = &mut self.pending[i];
        if let Some(deleted) = p.early.remove(&input) {
            return self.finish(
                i,
                if deleted {
                    Err(Error::request_cancelled())
                } else {
                    Ok(input)
                },
                deleted,
            );
        }
        p.early.clear();
        p.input = Some((branch, input));
        p.stage = Stage::Held;
        Ok(())
    }
    pub(super) fn event(&mut self, branch: &str, event: &Event) -> Result<(), Error> {
        let (input, deleted) = match &event.content {
            EventContent::Input(data) => {
                if let Some(sid) = &data.submission_id
                    && let Some(p) = self
                        .pending
                        .iter_mut()
                        .find(|p| p.submission == *sid && matches!(p.stage, Stage::Sending(_)))
                {
                    self.submitted.insert(event.id.clone());
                    p.input = Some((branch.into(), event.id.clone()));
                    p.stage = Stage::Held;
                }
                return Ok(());
            }
            EventContent::InputApplied(d) => (&d.input_id, false),
            EventContent::InputDeleted(d) => (&d.input_id, true),
            _ => return Ok(()),
        };
        if let Some(i) = self
            .pending
            .iter()
            .position(|p| p.holds(input) && !p.recovering())
        {
            let result = if deleted {
                Err(Error::request_cancelled())
            } else {
                Ok(input.clone())
            };
            self.finish(i, result, deleted)?;
        } else {
            for p in &mut self.pending {
                if matches!(
                    p.stage,
                    Stage::Sending(_) | Stage::Reading(_) | Stage::Checking(_)
                ) {
                    p.early.entry(input.clone()).or_insert(deleted);
                }
            }
        }
        Ok(())
    }

    fn finish(
        &mut self,
        i: usize,
        result: Result<String, Error>,
        deleted: bool,
    ) -> Result<(), Error> {
        let p = self.pending.remove(i);
        p.done.cancel();
        if result.is_ok() && p.stop_on_release && matches!(p.withdrawal, Withdrawal::Failed(_)) {
            self.stop = match self.stop {
                Stop::Sent | Stop::Repeat => Stop::Repeat,
                _ => Stop::Withdraw,
            };
        }
        if let Some(key) = p.key {
            if let Ok(mid) = &result {
                self.keys.insert(key, KeyState::Inserted(mid.clone()));
            } else if deleted {
                self.keys.insert(key, KeyState::NextAttempt(p.attempt + 1));
            }
        }
        for reply in p.replies {
            reply.respond_with_result(result.clone().map(v2::PromptResponse::new))?;
        }
        Ok(())
    }
    pub(super) fn abandon(&mut self) -> Result<(), Error> {
        for local in self.commands.drain(..) {
            local.cancel.cancel();
        }
        while let Some(p) = self.pending.first() {
            let error = if matches!(p.stage, Stage::Queued | Stage::Waiting)
                && p.cancelled.is_cancelled()
            {
                Error::request_cancelled()
            } else {
                rpc::unavailable()
            };
            self.finish(0, Err(error), false)?;
        }
        Ok(())
    }
    pub(super) fn cancel(&mut self) {
        for local in &self.commands {
            local.cancel.cancel();
        }
        for p in &mut self.pending {
            p.stop_on_release = true;
            if matches!(p.withdrawal, Withdrawal::Failed(_)) {
                p.withdrawal = Withdrawal::Initial;
            }
            p.cancelled.cancel();
        }
        if !matches!(self.stop, Stop::Sent | Stop::Repeat) {
            self.stop = Stop::Withdraw;
        }
    }
}

impl Session {
    pub(super) fn disconnected_v2(&mut self) -> Option<v2::SessionUpdate> {
        let command = self
            .v2
            .commands
            .front()
            .map(|local| local.cancel.is_cancelled());
        self.v2.lost(self.removing);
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
        let recorded = key.as_ref().and_then(|k| s.v2.keys.get(k));
        if let Some(KeyState::Inserted(mid)) = recorded {
            return reply.respond(v2::PromptResponse::new(mid.clone()));
        }
        let cancel = reply.cancellation();
        let previous =
            s.v2.pending
                .iter_mut()
                .rev()
                .find(|p| key.is_some() && p.key == key);
        let waiting = previous.as_ref().is_some_and(|p| {
            if p.replies
                .iter()
                .any(|reply| reply.cancellation().is_cancelled())
            {
                p.cancelled.cancel();
            }
            p.cancelled.is_cancelled()
        });
        let (token, done) = if let Some(p) = previous.filter(|_| !waiting) {
            p.replies.push(reply);
            (p.token, p.done.clone())
        } else {
            let token = Uuid::new_v4();
            let done = CancellationToken::new();
            let (attempt, stage) = s.v2.next_slot(key.as_ref());
            let sid = key
                .as_ref()
                .map_or_else(|| token.to_string(), |k| submission(&id, k, attempt));
            s.v2.pending.push(Pending {
                token,
                key,
                attempt,
                submission: sid,
                blocks: r.prompt,
                replies: vec![reply],
                cancelled: CancellationToken::new(),
                done: done.clone(),
                early: HashMap::new(),
                redirected: false,
                destination: None,
                input: None,
                withdrawal: Withdrawal::Initial,
                stop_on_release: false,
                stage: if waiting { Stage::Waiting } else { stage },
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
    fn start_command(&self, id: String) {
        let Some(Slot::Ready(s)) = self.sessions.get(&id) else {
            return;
        };
        let Some(local) = s.v2.commands.front() else {
            return;
        };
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
            let result = tokio::select! {
                biased;
                _=cancel.cancelled()=>Err(Error::request_cancelled()),
                result=crate::commands::run(&rpc,&id,&branch,&config,&name,&words,&cancel)=>result,
            };
            Work::PromptV2(id, Action::Command(token, result))
        });
    }
    pub(super) fn drive_v2(&mut self, id: String) -> Result<(), Error> {
        let rpc = self.rpc.clone();
        let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) else {
            return Ok(());
        };
        if s.recovery.is_some() || !rpc.ready() {
            return Ok(());
        }
        let v = &mut s.v2;
        for i in (0..v.pending.len()).rev() {
            let p = &mut v.pending[i];
            if !p.cancelled.is_cancelled() || matches!(p.withdrawal, Withdrawal::Failed(_)) {
                continue;
            }
            match &p.stage {
                Stage::Queued | Stage::Waiting => {
                    v.finish(i, Err(Error::request_cancelled()), false)?
                }
                Stage::Withdrawing | Stage::Reading(_) => return Ok(()),
                Stage::Checking(_) => break,
                Stage::Held => {
                    let (branch, input) = p.input.as_ref().unwrap();
                    #[derive(Serialize)]
                    #[serde(rename_all = "camelCase")]
                    struct Withdraw<'a> {
                        #[serde(flatten)]
                        target: Target<'a>,
                        input_id: &'a str,
                    }
                    let args = encode_native(Withdraw {
                        target: Target {
                            session_id: &id,
                            branch_id: branch,
                        },
                        input_id: input,
                    })?;
                    let token = p.token;
                    p.stage = Stage::Withdrawing;
                    self.spawn(async move {
                        let result = rpc
                            .call("session.input.withdraw", args)
                            .await
                            .map(|r| r["status"] == "deleted");
                        Work::PromptV2(id, Action::Withdrawn(token, result))
                    });
                    return Ok(());
                }
                _ => {}
            }
        }
        let branch = s.projection.branch.clone();
        for i in 0..v.pending.len() {
            if matches!(v.pending[i].stage, Stage::Waiting)
                && !v.pending[..i].iter().any(|p| p.key == v.pending[i].key)
            {
                let key = v.pending[i].key.as_ref().unwrap();
                if let Some(KeyState::Inserted(mid)) = v.keys.get(key) {
                    v.finish(i, Ok(mid.clone()), false)?;
                    return self.drive_v2(id);
                }
                let (attempt, stage) = v.next_slot(Some(key));
                let sid = submission(&id, key, attempt);
                let p = &mut v.pending[i];
                p.attempt = attempt;
                p.submission = sid;
                p.stage = stage;
            }
            let p = &mut v.pending[i];
            if matches!(p.stage, Stage::Reading(Check::Cold)) {
                break;
            }
            if let Stage::Checking(check) = p.stage {
                if check == Check::Cold && v.stop != Stop::None && !p.cancelled.is_cancelled() {
                    continue;
                }
                let (token, sid, n) = (p.token, p.submission.clone(), p.attempt);
                let key = p.key.clone();
                let destination = p.destination.clone();
                p.stage = Stage::Reading(check);
                self.spawn(async move {
                    let result = lookup(&rpc, &id, sid, key, n, check, destination).await;
                    Work::PromptV2(id, Action::Checked(token, result))
                });
                return Ok(());
            }
        }
        if v.pending
            .iter()
            .any(|p| p.cancelled.is_cancelled() && !matches!(p.withdrawal, Withdrawal::Failed(_)))
        {
            return Ok(());
        }
        if s.removing && (self.resumes.contains_key(&id) || !v.commands.is_empty()) {
            return Ok(());
        }
        match v.stop {
            Stop::Withdraw if s.removing => {
                if let Some(error) = v.pending.iter().find_map(|p| match &p.withdrawal {
                    Withdrawal::Failed(e) => Some(e.clone()),
                    _ => None,
                }) {
                    self.finish_close(&id, Err(error))?;
                    return self.drive_v2(id);
                }
                v.stop = Stop::Sent;
                let method = self.closing[&id].method;
                let approvals = s.approvals.clone();
                let mcp = self.mcp.clone();
                let methods = s.config.methods.clone();
                let submitted = v.submitted.clone();
                let args = encode_native(SessionId { session_id: &id })?;
                self.spawn(async move {
                    let result = tokio::time::timeout(std::time::Duration::from_secs(30), async {
                        approvals.close();
                        approvals.wait().await;
                        let method = if method == "session.close" {
                            close::stop(&rpc, &id, &methods, &submitted).await?;
                            "session.detach"
                        } else {
                            method
                        };
                        mcp.release(&id).await;
                        rpc.call(method, args).await
                    })
                    .await
                    .unwrap_or_else(|_| Err(Error::new(-32001, "Session close timed out")));
                    Work::Closed { id, result }
                });
                return Ok(());
            }
            Stop::Withdraw
                if s.projection.turn.is_none()
                    && v.activity.compacting.is_empty()
                    && v.activity.released.is_empty() =>
            {
                if !v.commands.is_empty() {
                    return Ok(());
                }
                v.stop = Stop::None;
                return self.drive_v2(id);
            }
            Stop::Withdraw => {
                v.stop = Stop::Sent;
                let args = encode_native(Target {
                    session_id: &id,
                    branch_id: &branch,
                })?;
                self.spawn(async move {
                    let result = rpc.call("session.stop", args).await;
                    Work::PromptV2(id, Action::Stopped(result))
                });
                return Ok(());
            }
            Stop::Returned if s.projection.turn.is_none() && v.activity.compacting.is_empty() => {
                if !v.commands.is_empty() {
                    return Ok(());
                }
                v.stop = Stop::None;
                return self.drive_v2(id);
            }
            Stop::None => {}
            _ => return Ok(()),
        }
        if self.resumes.contains_key(&id) {
            return Ok(());
        }
        if let Some((i, local)) = v.pending.iter().enumerate().find_map(|(i, p)| {
            let [Block::Text(t)] = p.blocks.as_slice() else {
                return None;
            };
            if !matches!(p.stage, Stage::Queued) {
                return None;
            }
            let (name, words) = crate::commands::parse_text(&t.text)?;
            Some((
                i,
                Local {
                    token: p.token,
                    name: name.into(),
                    words: words.into(),
                    cancel: CancellationToken::new(),
                },
            ))
        }) {
            let mid = local.token.to_string();
            let update = v2::SessionUpdate::UserMessage(
                v2::UserMessage::new(mid.clone()).content(std::mem::take(&mut v.pending[i].blocks)),
            );
            self.outbox.notify(
                &self.cx,
                "session/update",
                encode_native(v2::UpdateSessionNotification::new(id.clone(), update))?,
            )?;
            v.finish(i, Ok(mid), false)?;
            let active = s.active_v2();
            s.v2.commands.push_back(local);
            let first = s.v2.commands.len() == 1;
            if !active {
                let update = s.snapshot(None);
                self.update_v2(&id, update)?;
            }
            if first {
                self.start_command(id.clone());
            }
            return self.drive_v2(id);
        }
        let Some(p) = v
            .pending
            .iter_mut()
            .find(|p| !matches!(p.stage, Stage::Held | Stage::Withdrawing))
        else {
            return Ok(());
        };
        if !matches!(p.stage, Stage::Queued) {
            return Ok(());
        }
        let token = p.token;
        let sid = p.submission.clone();
        let blocks = p.blocks.clone();
        let config = s.config.clone();
        let cancel = p.cancelled.clone();
        let claimed = Arc::new(AtomicBool::new(false));
        p.destination = Some(branch.clone());
        p.stage = Stage::Sending(claimed.clone());
        let mcp = self.mcp.clone();
        let managed = self.managed();
        self.spawn(async move {
            let prepare = async {
                mcp.ensure(&id).await?;
                if let Some(model) = config.model {
                    crate::auth::ensure(&rpc, &model.provider_id, &managed).await?;
                }
                let parts =
                    crate::content::parse_v2(blocks, config.methods.contains("attachment.put"))?;
                crate::content::upload(&rpc, &id, parts, config.methods.contains("session.sources"))
                    .await
            };
            let result = async {
                #[derive(Serialize)]
                #[serde(rename_all = "camelCase")]
                struct Submit<'a> {
                    #[serde(flatten)]
                    lookup: Lookup<'a>,
                    user: UserInput,
                    mode: dim_agent_types::InputMode,
                    require_default: bool,
                }
                let user = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(Error::request_cancelled()),
                    user = prepare => user?,
                };
                let target = Target {
                    session_id: &id,
                    branch_id: &branch,
                };
                let lookup = Lookup {
                    target,
                    submission_id: &sid,
                };
                let args = encode_native(Submit {
                    lookup,
                    user,
                    mode: dim_agent_types::InputMode::Queue,
                    require_default: true,
                })?;
                if claimed.swap(true, Ordering::AcqRel) {
                    return Err(rpc::unavailable());
                }
                rpc.typed("session.submit", args).await
            }
            .await;
            Work::PromptV2(id, Action::Submitted(token, branch, result))
        });
        Ok(())
    }
    pub(super) fn action_v2(&mut self, id: String, action: Action) -> Result<(), Error> {
        let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) else {
            return Ok(());
        };
        if s.recovery.is_some() && !matches!(action, Action::Cancel(_)) {
            return Ok(());
        }
        let v = &mut s.v2;
        let find = |token| v.pending.iter().position(|p| p.token == token);
        match action {
            Action::Command(token, result) => {
                if v.commands.front().is_none_or(|local| local.token != token) {
                    return Ok(());
                }
                let local = v.commands.pop_front().unwrap();
                let mut output = None;
                let reason = if local.cancel.is_cancelled() {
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
                        Err(e) => activity::failure(&e.message, false),
                    }
                };
                let idle = s.settle_v2(reason);
                for update in output.into_iter().chain(idle) {
                    self.update_v2(&id, update)?;
                }
                self.start_command(id.clone());
            }
            Action::Cancel(token) => {
                if let Some(i) = find(token) {
                    v.pending[i].cancelled.cancel()
                }
            }
            Action::Stopped(result) => {
                v.stop = if s.removing || v.stop == Stop::Repeat {
                    Stop::Withdraw
                } else if result.is_ok() {
                    Stop::Returned
                } else {
                    Stop::None
                };
            }
            Action::Checked(token, result) => {
                if let Some(i) = find(token)
                    && let Stage::Reading(check) = v.pending[i].stage
                {
                    let p = &mut v.pending[i];
                    if p.input.is_none()
                        && matches!(check, Check::Confirm | Check::Recover(_))
                        && let Ok(
                            Receipt::Pending(_, _, _, input, _) | Receipt::Applied(_, input, _),
                        ) = &result
                    {
                        v.submitted.insert(input.clone());
                    }
                    match result {
                        Ok(Receipt::Free(n, sid, default)) => {
                            if check != Check::Confirm
                                && let Some(branch) = default
                                && branch != s.projection.branch
                            {
                                if let Some(update) = s.switch_v2() {
                                    self.outbox.notify(
                                        &self.cx,
                                        "session/update",
                                        encode_native(v2::UpdateSessionNotification::new(
                                            id.clone(),
                                            update,
                                        ))?,
                                    )?;
                                }
                                s.projection.enter_branch(branch);
                                s.projection.through = 0;
                            }
                            let p = &mut s.v2.pending[i];
                            p.early.clear();
                            p.attempt = n;
                            p.submission = sid;
                            p.stage = Stage::Queued;
                        }
                        Ok(Receipt::Pending(n, sid, branch, input, error)) => {
                            if let Some(error) = error
                                && matches!(p.withdrawal, Withdrawal::Retry)
                            {
                                p.withdrawal = Withdrawal::Failed(error);
                            }
                            p.attempt = n;
                            p.submission = sid;
                            v.bind(i, branch, input)?;
                        }
                        Ok(Receipt::Applied(branch, input, turn)) => {
                            if matches!(
                                check,
                                Check::Confirm | Check::Reconcile | Check::Recover(_)
                            ) && branch == s.projection.branch
                                && !p.early.contains_key(&input)
                            {
                                let echo = v2::SessionUpdate::UserMessage(
                                    v2::UserMessage::new(input.clone())
                                        .content(std::mem::take(&mut p.blocks)),
                                );
                                self.outbox.notify(
                                    &self.cx,
                                    "session/update",
                                    encode_native(v2::UpdateSessionNotification::new(
                                        id.clone(),
                                        echo,
                                    ))?,
                                )?;
                                v.activity.echoed.insert(input.clone());
                                if p.cancelled.is_cancelled() {
                                    v.activity.released.insert(input.clone());
                                }
                            }
                            v.finish(i, Ok(input), false)?;
                            if branch == s.projection.branch
                                && let Some(turn) = turn
                                && let Some(update) = s.recovered_turn(turn)
                            {
                                self.update_v2(&id, update)?;
                            }
                        }
                        Ok(Receipt::Deleted) => {
                            v.finish(i, Err(Error::request_cancelled()), true)?
                        }
                        Err(e) if p.input.is_some() => {
                            if p.cancelled.is_cancelled() {
                                p.withdrawal = Withdrawal::Failed(e);
                            }
                            let (branch, input) = p.input.take().unwrap();
                            v.bind(i, branch, input)?;
                        }
                        Err(e) => {
                            let cancelling = p.cancelled.is_cancelled();
                            v.finish(i, Err(e.clone()), false)?;
                            if cancelling {
                                v.stop = Stop::None;
                            }
                            if s.removing {
                                return self.finish_close(&id, Err(e));
                            }
                        }
                    }
                }
            }
            Action::Submitted(token, branch, result) => {
                if let Some(i) = find(token)
                    && let Stage::Sending(claimed) = &v.pending[i].stage
                {
                    let sent = claimed.load(Ordering::Acquire);
                    match result {
                        Ok(r) if r.event.sequence <= s.projection.through => {
                            v.bind(i, branch, r.event.id)?;
                            if let Some(p) = v.pending.get_mut(i).filter(|p| p.token == token) {
                                p.stage = Stage::Checking(Check::Existing);
                            }
                        }
                        Ok(r) => {
                            v.submitted.insert(r.event.id.clone());
                            v.bind(i, branch, r.event.id)?;
                        }
                        Err(e) if !sent || submission_rejected(&e) => v.finish(i, Err(e), false)?,
                        Err(e)
                            if e.data
                                .as_ref()
                                .is_some_and(|d| d["code"] == "daemon_unavailable") =>
                        {
                            return Ok(());
                        }
                        Err(e)
                            if !v.pending[i].redirected
                                && e.data.as_ref().is_some_and(|d| {
                                    matches!(
                                        d["nativeAppError"].as_str(),
                                        Some("branch_not_default" | "branch_ended")
                                    )
                                }) =>
                        {
                            v.pending[i].redirected = true;
                            v.pending[i].stage = Stage::Checking(Check::Redirect);
                        }
                        Err(_) => v.pending[i].stage = Stage::Checking(Check::Confirm),
                    }
                }
            }
            Action::Withdrawn(token, result) => {
                if let Some(i) = find(token)
                    && matches!(v.pending[i].stage, Stage::Withdrawing)
                {
                    match result {
                        Ok(true) => v.finish(i, Err(Error::request_cancelled()), true)?,
                        other => {
                            let p = &mut v.pending[i];
                            if matches!(p.withdrawal, Withdrawal::Retry) {
                                p.withdrawal = Withdrawal::Failed(
                                    other
                                        .err()
                                        .unwrap_or_else(|| submission_unknown(&id, &p.submission)),
                                );
                                p.stage = Stage::Held;
                            } else {
                                p.withdrawal = Withdrawal::Retry;
                                p.stage = Stage::Checking(Check::Confirm);
                            }
                        }
                    }
                }
            }
        }
        self.drive_v2(id)
    }
}
