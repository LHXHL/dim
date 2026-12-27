mod activity;
use super::*;
use sha2::{Digest, Sha256};
use std::sync::OnceLock;
use tokio::time::Instant;
use uuid::Uuid;
use v2::ContentBlock as Block;

#[derive(Default)]
pub(super) struct State {
    activity: activity::Activity,
    commands: std::collections::VecDeque<Local>,
    pending: Vec<Pending>,
    keys: HashMap<v2::IdempotencyKey, KeyState>,
    stop: Stop,
    close_error: Option<Error>,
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
    RepeatCompact(u64),
    Returned,
}

struct Local {
    token: Uuid,
    name: String,
    words: String,
    server_compact: bool,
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
    recovery: Option<Recovery>,
}
impl Pending {
    fn holds(&self, input: &str) -> bool {
        self.input.as_ref().is_some_and(|(_, id)| id == input)
    }
}

#[derive(Clone)]
struct Recovery {
    branch: String,
    until: Option<Instant>,
}
type Claim = Arc<OnceLock<Option<(u32, String)>>>;
enum Stage {
    Queued,
    Sending(Claim),
    Held,
    Withdrawing,
    Check,
    Reading,
}

pub(crate) enum Action {
    Cancel(Uuid),
    Command(Uuid, Result<Option<String>, Error>),
    Stopped(Result<Value, Error>),
    Delivered(Uuid, Option<(u32, String)>, Result<Delivery, Error>),
    Withdrawn(Uuid, Result<bool, Error>),
}
pub(crate) enum Delivery {
    Found(Receipt, bool),
    Rejected(Error),
    Redirect(String),
    Submitted(String, String),
    Command(String, String),
}
pub(crate) struct Receipt {
    branch: String,
    input: String,
    end: Result<Option<InputEnd>, Error>,
}
struct Search {
    found: Option<Receipt>,
    tree: dim_client::wire::BranchDirectory,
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

enum InputEnd {
    Applied,
    Deleted,
}

impl Page<'_> {
    async fn terminal(mut self, rpc: &Rpc, input: &str) -> Result<Option<InputEnd>, Error> {
        loop {
            let (page, next) = self.read(rpc).await?;
            for raw in page.events {
                match decode_native::<Event>(raw)?.content {
                    EventContent::InputApplied(d) if d.input_id == input => {
                        return Ok(Some(InputEnd::Applied));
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
        let page: dim_client::wire::History =
            rpc.typed("session.history", encode_native(self)?).await?;
        let next = page.next(self.after, self.through).map_err(cursor_error)?;
        Ok((page, next))
    }
}

pub(super) async fn recover_gap(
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
    let through = child
        .events
        .first()
        .map_or(prepared.through, |e| e.sequence.saturating_sub(1));
    while after < through {
        let (page, next) = Page {
            target: Target {
                session_id,
                branch_id: &prepared.branch,
            },
            after,
            through: Some(through),
        }
        .read(rpc)
        .await?;
        for raw in page.events {
            let event = decode_native::<Event>(raw)?;
            if start(&event).is_some_and(|sequence| outstanding.remove(&sequence))
                || matches!(&event.content, EventContent::TurnEnd(_))
                || matches!(
                    &event.content,
                    EventContent::ModelEnd(m)
                        if matches!(&m.outcome, ModelOutputOutcome::Failed { .. })
                )
            {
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

async fn lookup(rpc: &Rpc, id: &str, sid: &str) -> Result<Search, Error> {
    #[derive(Deserialize)]
    #[serde(tag = "status", rename_all = "lowercase")]
    enum Found {
        Accepted { event: Box<Event> },
        Unknown,
    }
    let tree: dim_client::wire::BranchDirectory = rpc
        .typed(
            "session.branches",
            encode_native(SessionId { session_id: id })?,
        )
        .await?;
    let mut found = None;
    for line in &tree.branches {
        let branch = &line.branch_id;
        let target = || Target {
            session_id: id,
            branch_id: branch,
        };
        let query = ReceiptQuery {
            lookup: Lookup {
                target: target(),
                submission_id: sid,
            },
            include_ended: true,
        };
        if let Found::Accepted { event } = rpc
            .typed("session.input_lookup", encode_native(query)?)
            .await?
        {
            let page = Page {
                target: target(),
                after: event.sequence,
                through: None,
            };
            let end = page.terminal(rpc, &event.id).await;
            found = Some(Receipt {
                branch: branch.clone(),
                input: event.id,
                end,
            });
            break;
        }
    }
    Ok(Search { found, tree })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionId<'a> {
    session_id: &'a str,
}

impl State {
    fn lost(&mut self, closing: bool, branch: &str) {
        for local in self.commands.drain(..) {
            local.cancel.cancel();
        }
        if closing {
            self.closed();
        } else if matches!(
            self.stop,
            Stop::Sent | Stop::Repeat | Stop::RepeatCompact(_)
        ) {
            self.stop = Stop::Withdraw;
        }
        for p in &mut self.pending {
            if let Stage::Sending(claim) = &p.stage
                && let Some((attempt, sid)) = claim.get_or_init(|| None)
            {
                p.attempt = *attempt;
                p.submission = sid.clone();
                p.recovery = Some(Recovery {
                    branch: branch.into(),
                    until: Some(Instant::now()),
                });
            }
            p.stage = if p.input.is_some() {
                Stage::Check
            } else {
                Stage::Queued
            };
        }
    }
    pub(super) fn restore(&mut self, same: bool, deadline: Instant) {
        for p in &mut self.pending {
            if let Some(r) = &mut p.recovery
                && r.until.is_some()
            {
                r.until = same.then_some(deadline);
            }
        }
    }
    pub(super) fn closed(&mut self) {
        self.close_error = None;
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
                if let Some(sid) = &data.submission_id {
                    for p in &mut self.pending {
                        if let Stage::Sending(claim) = &p.stage
                            && let Some(Some((n, sent))) = claim.get()
                            && sent == sid
                        {
                            p.attempt = *n;
                            p.submission = sent.clone();
                            p.input = Some((branch.into(), event.id.clone()));
                            p.stage = Stage::Held;
                            break;
                        }
                    }
                }
                return Ok(());
            }
            EventContent::InputApplied(d) => (&d.input_id, false),
            EventContent::InputDeleted(d) => (&d.input_id, true),
            _ => return Ok(()),
        };
        if let Some(i) = self.pending.iter().position(|p| p.holds(input)) {
            let result = if deleted {
                Err(Error::request_cancelled())
            } else {
                Ok(input.clone())
            };
            self.finish(i, result, deleted)?;
        } else {
            for p in &mut self.pending {
                if matches!(p.stage, Stage::Sending(_) | Stage::Reading | Stage::Check)
                    || p.recovery.is_some()
                {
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
        if result.is_ok() && p.stop_on_release && self.stop != Stop::Withdraw {
            self.stop = match self.stop {
                Stop::Sent | Stop::Repeat | Stop::RepeatCompact(_) => Stop::Repeat,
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
            let error = if matches!(p.stage, Stage::Queued) && p.cancelled.is_cancelled() {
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
        if !matches!(
            self.stop,
            Stop::Sent | Stop::Repeat | Stop::RepeatCompact(_)
        ) {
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
        self.v2.lost(self.removing, &self.projection.branch);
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
            s.v2.pending.push(Pending {
                token,
                key,
                attempt: 0,
                submission: token.to_string(),
                blocks: r.prompt,
                replies: vec![reply],
                cancelled: CancellationToken::new(),
                done: done.clone(),
                early: HashMap::new(),
                redirected: false,
                recovery: None,
                input: None,
                withdrawal: Withdrawal::Initial,
                stop_on_release: false,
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
    fn start_command(&self, id: String) {
        let Some(Slot::Ready(s)) = self.sessions.get(&id) else {
            return;
        };
        let Some(local) = s.v2.commands.front() else {
            return;
        };
        let server_compact = local.server_compact;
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
                _ = cancel.cancelled(), if !server_compact => Err(Error::request_cancelled()),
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
                Stage::Queued if p.recovery.is_none() => {
                    v.finish(i, Err(Error::request_cancelled()), false)?
                }
                Stage::Withdrawing | Stage::Reading => return Ok(()),
                Stage::Check => break,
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
        if let Some(p) = v
            .pending
            .iter_mut()
            .find(|p| matches!(p.stage, Stage::Check))
        {
            let (token, sid) = (p.token, p.submission.clone());
            p.stage = Stage::Reading;
            self.spawn(async move {
                let result = lookup(&rpc, &id, &sid).await.and_then(|s| {
                    s.found
                        .map(|r| Delivery::Found(r, true))
                        .ok_or_else(|| submission_unknown(&id, &sid))
                });
                Work::PromptV2(id, Action::Delivered(token, None, result))
            });
            return Ok(());
        }
        let recovering = v
            .pending
            .iter()
            .any(|p| p.recovery.is_some() && matches!(p.stage, Stage::Queued));
        if s.removing
            && v.pending.iter().any(|p| {
                matches!(
                    p.stage,
                    Stage::Sending(_) | Stage::Reading | Stage::Withdrawing
                )
            })
        {
            return Ok(());
        }
        if !recovering {
            match v.stop {
                Stop::Withdraw if s.removing => {
                    if let Some(error) = v.close_error.take().or_else(|| {
                        v.pending.iter().find_map(|p| match &p.withdrawal {
                            Withdrawal::Failed(e) => Some(e.clone()),
                            _ => None,
                        })
                    }) {
                        self.finish_close(&id, Err(error))?;
                        return self.drive_v2(id);
                    }
                    v.stop = Stop::Sent;
                    let method = self.closing[&id].method;
                    let approvals = s.approvals.clone();
                    let detach = self.mcp.release(&id);
                    let args = encode_native(SessionId { session_id: &id })?;
                    self.spawn(async move {
                        approvals.close();
                        tokio::join!(approvals.wait(), detach);
                        let result = rpc.call(method, args).await;
                        Work::Closed { id, result }
                    });
                    return Ok(());
                }
                Stop::Withdraw
                    if s.projection.turn.is_none()
                        && v.activity.compacting.is_empty()
                        && v.activity.released.is_empty()
                        && !v.commands.front().is_some_and(|c| c.server_compact) =>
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
                Stop::Returned
                    if s.projection.turn.is_none() && v.activity.compacting.is_empty() =>
                {
                    if !v.commands.is_empty() {
                        return Ok(());
                    }
                    v.stop = Stop::None;
                    return self.drive_v2(id);
                }
                Stop::None => {}
                _ => return Ok(()),
            }
        }
        let Some(i) = v
            .pending
            .iter()
            .position(|p| !matches!(p.stage, Stage::Held | Stage::Withdrawing))
        else {
            return Ok(());
        };
        let (previous, current) = v.pending.split_at_mut(i);
        let p = &mut current[0];
        if !matches!(p.stage, Stage::Queued) {
            return Ok(());
        }
        if let Some(key) = &p.key {
            if previous.iter().any(|other| other.key.as_ref() == Some(key)) {
                return Ok(());
            }
            match v.keys.get(key) {
                Some(KeyState::Inserted(mid)) => {
                    v.finish(i, Ok(mid.clone()), false)?;
                    return self.drive_v2(id);
                }
                Some(KeyState::NextAttempt(n)) => p.attempt = p.attempt.max(*n),
                None => {}
            }
            p.submission = submission(&id, key, p.attempt);
        }
        let (token, mut n, mut sid) = (p.token, p.attempt, p.submission.clone());
        let key = p.key.clone();
        let blocks = p.blocks.clone();
        let config = s.config.clone();
        let cancel = p.cancelled.clone();
        let claim = Claim::default();
        p.stage = Stage::Sending(claim.clone());
        let recovery = p.recovery.clone();
        let redirected = p.redirected;
        let mcp = self.mcp.clone();
        let managed = self.managed();
        self.spawn(async move {
            let result = async {
                if let Some(r) = recovery {
                    loop {
                        if claim.get().is_some() {
                            return Err(rpc::unavailable());
                        }
                        let search = lookup(&rpc, &id, &sid).await?;
                        if let Some(receipt) = search.found {
                            return Ok(Delivery::Found(receipt, true));
                        }
                        if cancel.is_cancelled() {
                            return Err(submission_unknown(&id, &sid));
                        }
                        let Some(until) = r.until.filter(|_| {
                            !search
                                .tree
                                .branches
                                .iter()
                                .any(|b| b.branch_id == r.branch && b.state == "ended")
                        }) else {
                            break;
                        };
                        if Instant::now() + RETRY >= until {
                            return Err(submission_unknown(&id, &sid));
                        }
                        tokio::time::sleep(RETRY).await;
                    }
                } else if let Some(key) = key.filter(|_| !redirected) {
                    while let Some(receipt) = lookup(&rpc, &id, &sid).await?.found {
                        if !matches!(receipt.end, Ok(Some(InputEnd::Deleted))) {
                            return Ok(Delivery::Found(receipt, false));
                        }
                        n += 1;
                        sid = submission(&id, &key, n);
                    }
                }
                if cancel.is_cancelled() {
                    return Err(Error::request_cancelled());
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
                let identity = Lookup {
                    target,
                    submission_id: &sid,
                };
                let args = encode_native(Submit {
                    lookup: identity,
                    user,
                    mode: dim_agent_types::InputMode::Queue,
                    require_default: true,
                })?;

                if claim.set(Some((n, sid.clone()))).is_err() {
                    return Err(rpc::unavailable());
                }
                match rpc.typed::<Submitted>("session.submit", args).await {
                    Ok(r) => Ok(Delivery::Submitted(branch, r.event.id)),
                    Err(e) if submission_rejected(&e) => Ok(Delivery::Rejected(e)),
                    Err(e)
                        if e.data
                            .as_ref()
                            .is_some_and(|d| d["code"] == "daemon_unavailable") =>
                    {
                        Err(e)
                    }
                    Err(e) => {
                        let search = lookup(&rpc, &id, &sid).await?;
                        if let Some(receipt) = search.found {
                            return Ok(Delivery::Found(receipt, true));
                        }
                        if !redirected
                            && e.data.as_ref().is_some_and(|d| {
                                matches!(
                                    d["nativeAppError"].as_str(),
                                    Some("branch_not_default" | "branch_ended")
                                )
                            })
                            && let Some(next) = search.tree.default_branch_id
                        {
                            return Ok(Delivery::Redirect(next));
                        }
                        Err(submission_unknown(&id, &sid))
                    }
                }
            }
            .await;
            Work::PromptV2(id, Action::Delivered(token, Some((n, sid)), result))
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
        let notify = |update| {
            self.outbox.notify(
                &self.cx,
                "session/update",
                encode_native(v2::UpdateSessionNotification::new(id.clone(), update))?,
            )
        };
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
                v.stop = if s.removing
                    || v.stop == Stop::Repeat
                    || matches!(
                        v.stop,
                        Stop::RepeatCompact(seq) if v.activity.compacting.contains(&seq)
                    ) {
                    Stop::Withdraw
                } else if result.is_ok() {
                    Stop::Returned
                } else {
                    Stop::None
                };
            }
            Action::Delivered(token, sent, result) => {
                if let Some(i) = find(token)
                    && matches!(
                        (&v.pending[i].stage, &sent),
                        (Stage::Sending(_), Some(_)) | (Stage::Reading, None)
                    )
                {
                    let p = &mut v.pending[i];
                    if let Some((n, sid)) = sent {
                        p.submission = sid;
                        p.attempt = n;
                    }
                    p.recovery = None;
                    match result {
                        Ok(Delivery::Rejected(error)) => v.finish(i, Err(error), false)?,
                        Ok(Delivery::Command(name, words)) => {
                            if p.cancelled.is_cancelled() {
                                v.finish(i, Err(Error::request_cancelled()), false)?;
                                return self.drive_v2(id);
                            }
                            let local = Local {
                                server_compact: name == "compact"
                                    && words.is_empty()
                                    && s.config.methods.contains("session.context.compact"),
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
                        Ok(Delivery::Redirect(branch)) => {
                            p.stage = Stage::Queued;
                            p.redirected = true;
                            if branch != s.projection.branch {
                                if let Some(update) = s.switch_v2() {
                                    notify(update)?;
                                }
                                s.projection.enter_branch(branch);
                                s.projection.through = 0;
                            }
                        }
                        Ok(Delivery::Submitted(branch, input)) => {
                            if !p.early.contains_key(&input) {
                                p.input = Some((branch, input));
                                p.stage = Stage::Check;
                            } else {
                                v.bind(i, branch, input)?;
                            }
                        }
                        Ok(Delivery::Found(Receipt { branch, input, end }, echo)) => match end {
                            Ok(Some(InputEnd::Applied)) => {
                                if echo
                                    && branch == s.projection.branch
                                    && !p.early.contains_key(&input)
                                {
                                    let echo = v2::SessionUpdate::UserMessage(
                                        v2::UserMessage::new(input.clone())
                                            .content(std::mem::take(&mut p.blocks)),
                                    );
                                    notify(echo)?;
                                    v.activity.echoed.insert(input.clone());
                                    if p.cancelled.is_cancelled() {
                                        v.activity.released.insert(input.clone());
                                    }
                                }
                                v.finish(i, Ok(input), false)?;
                            }

                            Ok(Some(InputEnd::Deleted)) => {
                                v.finish(i, Err(Error::request_cancelled()), true)?
                            }
                            pending => {
                                if let Err(e) = pending
                                    && matches!(p.withdrawal, Withdrawal::Retry)
                                {
                                    p.withdrawal = Withdrawal::Failed(e);
                                }
                                v.bind(i, branch, input)?;
                            }
                        },
                        Err(e) if p.input.is_some() => {
                            if p.cancelled.is_cancelled() {
                                p.withdrawal = Withdrawal::Failed(e);
                            }
                            let (branch, input) = p.input.take().unwrap();
                            v.bind(i, branch, input)?;
                        }
                        Err(e) => {
                            if e.data
                                .as_ref()
                                .is_some_and(|d| d["code"] == "daemon_unavailable")
                            {
                                return Ok(());
                            }
                            if s.removing && e.code != Error::request_cancelled().code {
                                v.close_error = Some(e.clone());
                            }
                            v.finish(i, Err(e), false)?;
                        }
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
                                p.stage = Stage::Check;
                            }
                        }
                    }
                }
            }
        }
        self.drive_v2(id)
    }
}
