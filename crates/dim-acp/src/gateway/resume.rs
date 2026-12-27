use super::*;
use dim_client::wire::BranchDirectory;
use std::time::Duration;
use v2::SessionUpdate as Update;

const HELD_BYTES: usize = 8 * 1024 * 1024;

pub(super) struct Pending {
    pub(super) token: u64,
    reply: Responder,
    phase: Phase,
    stop: CancellationToken,
    pub(super) held: Held,
    pub(super) actions: Vec<prompts::Action>,
    replay: bool,
}

enum Phase {
    Preparing(crate::mcp::Bindings),
    Cleaning(Error),
}

impl Pending {
    pub(super) fn preparing(&self, token: u64) -> bool {
        self.token == token && matches!(self.phase, Phase::Preparing(_))
    }

    pub(super) fn interrupt(&self) {
        if matches!(self.phase, Phase::Preparing(_)) {
            self.stop.cancel();
        }
    }

    pub(super) fn cancelled(&self) -> bool {
        self.reply.cancellation().is_cancelled()
    }

    pub(super) fn abort(self, error: Error) -> Result<(), Error> {
        self.stop.cancel();
        self.reply.respond_with_error(error)
    }
}

#[derive(Default)]
pub(super) struct Held {
    notices: Vec<(String, Value)>,
    bytes: usize,
}

impl Held {
    pub(super) fn push(&mut self, method: &str, params: &Value) -> Result<bool, Error> {
        let size = |value: &Value| {
            serde_json::to_vec(value)
                .map(|v| v.len())
                .map_err(|_| Error::internal_error())
        };
        let mut bytes = self.bytes + size(params)?;
        let replace = method == "session.model.progress"
            && self.notices.last().is_some_and(|(last, prev)| {
                last == method
                    && ["branchId", "requestId", "textOffset"]
                        .iter()
                        .all(|key| prev[*key] == params[*key])
            });
        if replace {
            bytes -= size(&self.notices.last().unwrap().1)?;
        }
        if bytes > HELD_BYTES || (!replace && self.notices.len() >= 4096) {
            return Ok(false);
        }
        if replace {
            self.notices.pop();
        }
        self.notices.push((method.into(), params.clone()));
        self.bytes = bytes;
        Ok(true)
    }
}

#[derive(Default)]
pub(super) struct Switch {
    token: u64,
    held: Held,
    gaps: HashMap<String, Gap>,
}

struct Gap {
    first: u64,
    last: u64,
    after: u64,
}

impl Switch {
    pub(super) fn hold(&mut self, method: &str, params: &Value) -> Result<bool, Error> {
        if !matches!(
            method,
            "session.event" | "session.display" | "session.model.progress"
        ) || default_changed(method, params)
        {
            return Ok(false);
        }
        if self.gaps.is_empty() && self.held.push(method, params)? {
            return Ok(true);
        }
        for (_, notice) in std::mem::take(&mut self.held).notices {
            self.record(&notice)?;
        }
        self.record(params)?;
        Ok(true)
    }

    fn record(&mut self, params: &Value) -> Result<(), Error> {
        let Some(event) = params.get("event").or_else(|| params.get("item")) else {
            return Ok(());
        };
        let branch = params["branchId"]
            .as_str()
            .ok_or_else(Error::internal_error)?;
        let sequence = event["sequence"]
            .as_u64()
            .ok_or_else(Error::internal_error)?;
        let gap = self.gaps.entry(branch.into()).or_insert(Gap {
            first: sequence,
            last: sequence,
            after: 0,
        });
        gap.last = gap.last.max(sequence);
        Ok(())
    }
}

pub(crate) struct CatchUp {
    events: Vec<Event>,
    cursor: u64,
}

pub(crate) struct Ready {
    snapshot: Snapshot,
    attached: Attached,
}

pub(crate) struct Snapshot {
    session: Box<Session>,
    updates: Vec<Update>,
    default: Option<String>,
}

impl Snapshot {
    async fn before_gap(mut self, rpc: &Rpc, id: &str, first: u64) -> Result<Self, Error> {
        let s = &mut self.session;
        let branch = s.projection.branch.clone();
        let through = s.projection.through;
        s.projection = Projection::new(&branch, s.cwd.clone(), false);
        s.v2.activity = Default::default();
        let mut tools = std::collections::BTreeMap::new();
        'pages: loop {
            let (page, next) = step(forward(
                rpc,
                id,
                &branch,
                s.projection.through,
                Some(through),
            ))
            .await?;
            for raw in page.events {
                let event: Event = decode_native(raw)?;
                if event.sequence == first {
                    break 'pages;
                }
                let updates = s.project_v2(&event);
                match event.content {
                    EventContent::ExecStarted(task) => {
                        tools.insert(task.task_id, updates);
                    }
                    EventContent::ExecEnded(task) => {
                        tools.remove(&task.task_id);
                    }
                    _ => {}
                }
            }
            s.projection.through = next
                .ok_or_else(|| cursor_error("Missing first event during branch switch".into()))?;
        }
        self.updates = tools
            .into_values()
            .flatten()
            .filter(|u| matches!(u, Update::ToolCallUpdate(_)))
            .collect();
        self.default = directory(rpc, id).await?.default_branch_id;
        Ok(self)
    }
}

fn default_changed(method: &str, params: &Value) -> bool {
    let event = match method {
        "session.event" => &params["event"],
        "session.display" => &params["item"],
        _ => return false,
    };
    params["branchId"] == ROOT_BRANCH_ID && event["type"] == "branch" && event["name"] == "default"
}

impl Session {
    fn adopt(&mut self, session: Session) {
        self.v2.activity = session.v2.activity;
        self.v2.root_through = self.v2.root_through.max(session.v2.root_through);
        self.projection = session.projection;
        self.config = session.config;
        self.model_through = session.model_through;
        self.question_through = session.question_through;
        self.questions = session.questions;
    }
}

async fn step<T>(future: impl Future<Output = Result<T, Error>>) -> Result<T, Error> {
    tokio::time::timeout(Duration::from_secs(30), future)
        .await
        .map_err(|_| Error::new(-32001, "Session resume timed out"))?
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Read<'a> {
    session_id: &'a str,
    branch_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    through: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    after: Option<Value>,
}

impl<'a> Read<'a> {
    pub(super) fn new(session_id: &'a str, branch_id: &'a str) -> Self {
        Self {
            session_id,
            branch_id,
            through: None,
            after: None,
        }
    }

    pub(super) fn advance(
        &mut self,
        branch: String,
        through: u64,
        next: Option<Value>,
    ) -> Result<bool, Error> {
        if branch != self.branch_id
            || self.through.is_some_and(|cut| cut != through)
            || next.is_some() && next == self.after
        {
            return Err(Error::internal_error());
        }
        self.through = Some(through);
        self.after = next;
        Ok(self.after.is_some())
    }

    pub(super) async fn tasks(
        &mut self,
        rpc: &Rpc,
    ) -> Result<Vec<dim_agent_types::PendingExec>, Error> {
        let mut tasks = Vec::new();
        loop {
            let page: PendingTasks =
                step(rpc.typed("session.exec.pending", encode_native(&*self)?)).await?;
            tasks.extend(page.tasks);
            if !self.advance(page.branch_id, page.through, page.next)? {
                return Ok(tasks);
            }
        }
    }

    async fn pending(&mut self, rpc: &Rpc, s: &mut Session) -> Result<Vec<Update>, Error> {
        let tasks = if s.config.methods.contains("session.exec.pending") {
            Some(self.tasks(rpc).await?)
        } else {
            None
        };
        let mut inputs = Vec::new();
        for method in ["session.input.pending", "session.question.pending"] {
            if !s.config.methods.contains(method) {
                continue;
            }
            loop {
                let value = step(rpc.call(method, encode_native(&*self)?)).await?;
                let (branch, through, next) = match method {
                    "session.input.pending" => {
                        let page: PendingInputs = decode_native(value)?;
                        inputs.extend(page.inputs);
                        (page.branch_id, page.through, page.next)
                    }
                    _ => {
                        let page: PendingQuestions = decode_native(value)?;
                        s.question_through
                            .insert(page.branch_id.clone(), page.through);
                        for batch in page.batches {
                            let calls: Vec<_> = batch
                                .calls
                                .into_iter()
                                .map(|call| ToolCallView {
                                    id: call.id,
                                    name: call.name,
                                    input: call.input,
                                    mcp: None,
                                })
                                .collect();
                            s.questions.asked(
                                &page.branch_id,
                                &batch.event_id,
                                &batch.request_id,
                                &calls,
                            );
                        }
                        (page.branch_id, page.through, page.next)
                    }
                };
                if !self.advance(branch, through, next)? {
                    break;
                }
            }
        }
        let updates = if let Some(tasks) = tasks {
            s.sync_v2(&tasks, &inputs, s.projection.turn.clone())
        } else {
            s.v2.sync_inputs(&inputs, &s.config);
            Vec::new()
        };
        for input in inputs {
            s.projection.pending_input(input);
        }
        Ok(updates
            .into_iter()
            .filter(|u| !matches!(u, Update::StateUpdate(_)))
            .collect())
    }

    async fn current(&mut self, rpc: &Rpc, s: &mut Session) -> Result<(), Error> {
        let state: TurnRead = step(rpc.typed("session.turn.get", encode_native(&*self)?)).await?;
        if state.branch_id != self.branch_id {
            return Err(Error::internal_error());
        }
        self.through = Some(state.through);
        s.projection.through = state.through;
        let after = state.turn.as_ref().map_or(0, |turn| turn.sequence);
        s.projection.turn = state
            .turn
            .filter(|turn| !turn.ended)
            .map(|turn| turn.turn_id);
        scan(
            rpc,
            self.session_id,
            self.branch_id,
            after,
            state.through,
            |event| {
                if matches!(
                    &event.content,
                    EventContent::CompactionStart(_)
                        | EventContent::Compaction(_)
                        | EventContent::CompactionSummary(_)
                        | EventContent::ModelStart(_)
                        | EventContent::ModelEnd(_)
                ) {
                    let _ = s.project_v2(&event);
                }
                false
            },
        )
        .await?;
        if let Some(active) = state.output {
            s.projection.active_output(&active);
        }
        Ok(())
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Page<'a> {
    #[serde(flatten)]
    pub(super) target: Target<'a>,
    pub(super) after: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) through: Option<u64>,
}

async fn forward(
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

impl Page<'_> {
    pub(super) async fn read(
        &self,
        rpc: &Rpc,
    ) -> Result<(dim_client::wire::History, Option<u64>), Error> {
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

pub(super) async fn scan(
    rpc: &Rpc,
    id: &str,
    branch: &str,
    mut after: u64,
    through: u64,
    mut visit: impl FnMut(Event) -> bool,
) -> Result<bool, Error> {
    while after < through {
        let (page, next) = step(forward(rpc, id, branch, after, Some(through))).await?;
        for raw in page.events {
            if visit(decode_native(raw)?) {
                return Ok(true);
            }
        }
        let Some(cursor) = next else { break };
        after = cursor;
    }
    Ok(false)
}

pub(super) async fn recover_compactions(
    rpc: &Rpc,
    id: &str,
    prepared: &mut Prepared,
    (after, mut outstanding): (u64, HashSet<u64>),
    same_instance: bool,
) -> Result<HashSet<u64>, Error> {
    let child = prepared.history.last_mut().expect("a history window");
    let through = child
        .events
        .first()
        .map_or(prepared.through, |event| event.sequence.saturating_sub(1));
    let start = |event: &Event| match &event.content {
        EventContent::Compaction(end) => end.start,
        EventContent::CompactionSummary(end) => end.start,
        _ => None,
    };
    let mut started = HashMap::new();
    let mut missing = Vec::new();
    scan(rpc, id, &prepared.branch, after, through, |event| {
        if let Some(sequence) = start(&event) {
            started.remove(&sequence);
            if outstanding.remove(&sequence) {
                missing.push(event);
            }
        } else if same_instance && matches!(event.content, EventContent::CompactionStart(_)) {
            started.insert(event.sequence, event);
        }
        false
    })
    .await?;
    for sequence in child.events.iter().filter_map(start) {
        outstanding.remove(&sequence);
    }
    if !missing.is_empty() || !started.is_empty() {
        child.events.extend(missing);
        child.events.extend(started.into_values());
        child.events.sort_by_key(|event| event.sequence);
    }
    if same_instance {
        outstanding.clear();
    }
    Ok(outstanding)
}

pub(super) async fn directory(rpc: &Rpc, id: &str) -> Result<BranchDirectory, Error> {
    step(rpc.typed(
        "session.branches",
        encode_native(SessionId { session_id: id })?,
    ))
    .await
}

pub(super) fn default_branch<'a>(
    tree: Option<&'a BranchDirectory>,
    attached: &'a Attached,
) -> &'a str {
    tree.and_then(|tree| tree.default_branch_id.as_deref())
        .or_else(|| {
            attached
                .default_branch
                .as_ref()
                .map(|b| b.branch_id.as_str())
        })
        .unwrap_or(ROOT_BRANCH_ID)
}

async fn branch_config(
    rpc: &Rpc,
    id: &str,
    branch: &str,
    attached: Option<&Attached>,
) -> Result<Config, Error> {
    let model = if let Some(attached) = attached.filter(|_| branch == ROOT_BRANCH_ID) {
        attached.configuration()
    } else if rpc.supports("session.model.get") {
        step(crate::config::adopted(rpc, id, branch, None)).await?.1
    } else {
        None
    };
    step(Config::read(rpc, id, branch, model)).await
}

async fn prepare(
    rpc: &Rpc,
    id: &str,
    args: v2::ResumeSessionRequest,
    replay: Option<Replay>,
) -> Result<Box<Ready>, Error> {
    let cwd = canonical(&args.cwd.into_inner()).await?;
    let attached = step(attach_session(rpc, id, Some(cwd.clone()), None)).await?;
    let tree = directory(rpc, id).await?;
    let branch = default_branch(Some(&tree), &attached);
    let mut config = branch_config(rpc, id, branch, Some(&attached)).await?;
    for option in args.config_options {
        if let Some(value) = option.value.as_id() {
            match step(
                config
                    .clone()
                    .set(rpc, id, branch, &option.config_id.0, &value.0, true),
            )
            .await
            {
                Ok(updated) => config = updated.config,
                Err(error)
                    if error.code == agent_client_protocol::ErrorCode::INVALID_PARAMS
                        && error.data.is_none() => {}
                Err(error) => return Err(error),
            }
        }
    }
    let replay = replay.map(|replay| (replay, Chain::new(Some(&tree), branch)));
    let mut snapshot = snapshot(rpc, id, branch, cwd, config, replay).await?;
    if snapshot.default.as_deref().is_some_and(|b| b != branch) {
        return Err(busy());
    }
    snapshot.session.grantable = attached.origin.as_deref().is_some_and(|o| o != "internal")
        && attached.parent_session_id.is_none();
    snapshot.session.agent_id = attached.agent_id.clone();
    Ok(Box::new(Ready { snapshot, attached }))
}

async fn snapshot(
    rpc: &Rpc,
    id: &str,
    branch: &str,
    cwd: String,
    config: Config,
    replay: Option<(Replay, Chain)>,
) -> Result<Snapshot, Error> {
    let mut session = Box::new(Session {
        v2: prompts::State::default(),
        goal: goal::State::default(),
        grantable: false,
        projection: Projection::new(branch, cwd.clone(), false),
        cwd,
        config,
        agent_id: None,
        prompt: None,
        command: None,
        configuring: false,
        policy_revision: 0,
        model_through: 0,
        questions: Default::default(),
        question_through: HashMap::new(),
        usage_pending: false,
        title_revision: None,
        subagents: Default::default(),
        stopping: false,
        removing: false,
        approvals: TaskTracker::new(),
        pending_remove: None,
        recovery: None,
        chain: None,
        before: None,
    });
    let mut read = Read::new(id, branch);
    if let Some((replay, chain)) = replay {
        if !chain.reaches_root {
            return Err(Error::new(-32603, "Session ancestry is incomplete"));
        }
        read.through = Some(replay.history(rpc, id, &chain, &mut session).await?);
    } else {
        read.current(rpc, &mut session).await?;
    }
    if rpc.supports("session.model.get") {
        let (cut, model) = step(crate::config::adopted(rpc, id, branch, read.through)).await?;
        if Some(cut) != read.through {
            return Err(Error::internal_error());
        }
        session.model_through = cut;
        if model.is_some() {
            session.config.model = model;
        }
    }
    let updates = read.pending(rpc, &mut session).await?;
    let verified = directory(rpc, id).await?;
    if let Some(root) = verified
        .branches
        .iter()
        .find(|b| b.branch_id == ROOT_BRANCH_ID)
    {
        session.v2.root_through = root.head;
    }
    Ok(Snapshot {
        session,
        updates,
        default: verified.default_branch_id,
    })
}

struct Replay {
    outbox: Outbox,
    incoming: mpsc::Sender<Incoming>,
    generation: u64,
    token: u64,
}

impl Replay {
    async fn emit(&self, id: &str, update: Update) -> Result<(), Error> {
        let mut params = encode_native(v2::UpdateSessionNotification::new(id, update))?;
        let size = serde_json::to_vec(&params)
            .map_err(|_| Error::internal_error())?
            .len()
            + 128;
        if size > crate::FRAME_LIMIT {
            return Err(Error::new(
                -32001,
                "Session update exceeds the output frame limit",
            ));
        }
        loop {
            let (ack, received) = tokio::sync::oneshot::channel();
            let frame = Work::ReplayFrame(id.into(), self.token, params, size, ack);
            self.incoming
                .send(Incoming::Work(self.generation, Box::new(frame)))
                .await
                .map_err(|_| rpc::unavailable())?;
            let Some(retry) = received.await.map_err(|_| rpc::unavailable())?? else {
                return Ok(());
            };
            params = retry;
            step(self.outbox.drained()).await?;
        }
    }

    async fn history(
        &self,
        rpc: &Rpc,
        id: &str,
        chain: &Chain,
        s: &mut Session,
    ) -> Result<u64, Error> {
        let mut seen = HashSet::new();
        for index in 0..=chain.current() {
            let branch = chain.branch(index);
            s.projection.enter_branch(branch);
            let mut after = 0;
            let mut through = chain.cut(index);
            loop {
                let (page, next) = step(forward(rpc, id, branch, after, through)).await?;
                through = Some(page.through);
                for raw in page.events {
                    let event: Event = decode_native(raw)?;
                    if event.sequence <= after {
                        return Err(Error::internal_error());
                    }
                    after = event.sequence;
                    if index != chain.current()
                        && matches!(event.content, EventContent::InputApplied(_))
                    {
                        continue;
                    }
                    step(s.hydrate_v2(rpc, id, &event, true)).await?;
                    for update in s.project_v2(&event) {
                        let update = match update {
                            Update::StateUpdate(_) => continue,
                            Update::AgentMessageChunk(c) if seen.insert(c.message_id.clone()) => {
                                Update::AgentMessage(
                                    v2::AgentMessage::new(c.message_id).content(vec![c.content]),
                                )
                            }
                            Update::AgentThoughtChunk(c) if seen.insert(c.message_id.clone()) => {
                                Update::AgentThought(
                                    v2::AgentThought::new(c.message_id).content(vec![c.content]),
                                )
                            }
                            other => other,
                        };
                        self.emit(id, update).await?;
                    }
                    if let EventContent::ModelEnd(end) = event.content {
                        seen.remove(&v2::MessageId::new(end.request_id.clone()));
                        seen.remove(&v2::MessageId::new(format!("thought:{}", end.request_id)));
                    }
                }
                let Some(cursor) = next else {
                    s.projection.through = page.through;
                    break;
                };
                after = cursor;
            }
            if index != chain.current() {
                for update in s.leave_ancestor() {
                    self.emit(id, update).await?;
                }
            }
        }
        if !self.outbox.replay_fits(HELD_BYTES) {
            step(self.outbox.drained()).await?;
        }
        Ok(s.projection.through)
    }
}

impl Gateway {
    pub(super) fn begin_switch(&mut self, id: String, branch: Option<String>) {
        let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) else {
            return;
        };
        self.next_preparation += 1;
        let token = self.next_preparation;
        s.v2.switching.get_or_insert_default().token = token;
        let cwd = s.cwd.clone();
        let rpc = self.rpc.clone();
        self.spawn(async move {
            let result = async {
                let branch = match branch {
                    Some(branch) => branch,
                    None => {
                        tokio::time::sleep(RETRY).await;
                        directory(&rpc, &id)
                            .await?
                            .default_branch_id
                            .ok_or_else(Error::internal_error)?
                    }
                };
                let config = branch_config(&rpc, &id, &branch, None).await?;
                snapshot(&rpc, &id, &branch, cwd, config, None).await
            }
            .await;
            Work::Switched(id, token, result)
        });
    }

    pub(super) async fn switched(
        &mut self,
        id: String,
        token: u64,
        result: Result<Snapshot, Error>,
    ) -> Result<(), Error> {
        let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) else {
            return Ok(());
        };
        let Some(switch) = s.v2.switching.as_mut().filter(|v| v.token == token) else {
            return Ok(());
        };
        if s.removing
            && !switch.gaps.is_empty()
            && let Err(error) = &result
        {
            self.finish_close(&id, Err(error.clone()))?;
            self.begin_switch(id, None);
            return Ok(());
        }
        if let Ok(snapshot) = result {
            if let Some(branch) = &snapshot.default
                && branch != &snapshot.session.projection.branch
                && !s.removing
            {
                self.begin_switch(id, Some(branch.clone()));
                return Ok(());
            }
            let projection = &snapshot.session.projection;
            if s.projection.branch != projection.branch {
                if let Some(gap) = switch.gaps.get_mut(&projection.branch) {
                    if gap.first <= projection.through {
                        let first = gap.first;
                        let rpc = self.rpc.clone();
                        self.spawn(async move {
                            let result = snapshot.before_gap(&rpc, &id, first).await;
                            Work::Switched(id, token, result)
                        });
                        return Ok(());
                    }
                    gap.after = projection.through;
                }
                let Snapshot {
                    session, updates, ..
                } = snapshot;
                let configured = s.config.v2_options() != session.config.v2_options();
                let before = s.snapshot(None);
                let old = s.switch_v2();
                s.adopt(*session);
                let current = s.snapshot(None);
                let current = if old.is_some() {
                    (s.active_v2() || !updates.is_empty()).then_some(current)
                } else {
                    (before != current).then_some(current)
                };
                for update in old.into_iter().chain(updates).chain(current) {
                    self.update_v2(&id, update)?;
                }
                if configured {
                    self.update_configured(&id).await?;
                }
            }
        } else if !s.removing {
            self.begin_switch(id, None);
            return Ok(());
        }
        self.drain_switch(id, token, false).await
    }

    async fn drain_switch(&mut self, id: String, token: u64, retry: bool) -> Result<(), Error> {
        let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) else {
            return Ok(());
        };
        let Some(switch) = s.v2.switching.as_mut().filter(|v| v.token == token) else {
            return Ok(());
        };
        if let Some((branch, gap)) = switch.gaps.iter().next() {
            let branch = branch.clone();
            let after = gap.after;
            let last = gap.last;
            let rpc = self.rpc.clone();
            let outbox = self.outbox.clone();
            self.spawn(async move {
                if retry {
                    tokio::time::sleep(RETRY).await;
                }
                let result = async {
                    let (page, next) = step(forward(&rpc, &id, &branch, after, None)).await?;
                    let cursor = next.unwrap_or(page.through);
                    if cursor <= after {
                        return Err(cursor_error("History did not advance".into()));
                    }
                    let events = page
                        .events
                        .into_iter()
                        .map(decode_native)
                        .collect::<Result<Vec<Event>, _>>()?;
                    if cursor >= last && !events.iter().any(|event| event.sequence == last) {
                        return Err(cursor_error(
                            "Missing last event during branch switch".into(),
                        ));
                    }
                    outbox.drained().await?;
                    Ok(CatchUp { events, cursor })
                }
                .await;
                Work::SwitchPage(id, token, branch, result)
            });
            return Ok(());
        }
        for (method, params) in std::mem::take(&mut switch.held).notices {
            self.dispatch_notice(method, params).await?;
        }
        if let Some(Slot::Ready(s)) = self.sessions.get_mut(&id)
            && s.v2
                .switching
                .as_ref()
                .is_some_and(|switch| switch.token == token)
        {
            s.v2.switching = None;
        }
        self.questions(&id);
        self.drive_v2(id)
    }

    pub(super) async fn switch_page(
        &mut self,
        id: String,
        token: u64,
        branch: String,
        result: Result<CatchUp, Error>,
    ) -> Result<(), Error> {
        let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) else {
            return Ok(());
        };
        let Some(switch) = s.v2.switching.as_mut().filter(|v| v.token == token) else {
            return Ok(());
        };
        let page = match result {
            Ok(page) => page,
            Err(error) => {
                if s.removing {
                    self.finish_close(&id, Err(error))?;
                }
                return self.drain_switch(id, token, true).await;
            }
        };
        let gap = switch.gaps.get_mut(&branch).unwrap();
        let range = gap.first..=gap.last;
        if page.cursor >= gap.last {
            switch.gaps.remove(&branch);
        } else {
            gap.after = page.cursor;
            gap.first = gap.first.max(page.cursor + 1);
        }
        for event in page.events {
            if range.contains(&event.sequence) {
                self.event_notice(EventNotice {
                    session_id: id.clone(),
                    branch_id: branch.clone(),
                    event,
                })
                .await?;
            }
        }
        self.drain_switch(id, token, false).await
    }

    pub(super) fn resume_v2(
        &mut self,
        mut args: v2::ResumeSessionRequest,
        reply: Responder,
    ) -> Result<(), Error> {
        let id = args.session_id.to_string();
        let mut ids = HashSet::new();
        if let Err(error) = establishment(&args.cwd.0, args.additional_directories.len()) {
            return reply.respond_with_error(error);
        }
        if !matches!(args.replay_from, None | Some(v2::ReplayFrom::Start(_)))
            || args.system_prompt.is_some()
            || !args.config_options.is_empty() && !self.options_supported()
            || args.config_options.iter().any(|item| {
                !ids.insert(&item.config_id)
                    || matches!(item.value, v2::SessionConfigOptionValue::Other(_))
            })
            || !args.mcp_servers.is_empty() && !self.mcp.supported()
        {
            return reply.respond_with_error(Error::invalid_params());
        }
        if let Some(close) = self.closing.get_mut(&id) {
            if close.method == "session.delete" {
                return reply.respond_with_error(self.missing(id));
            }
            if close.queued.is_some() {
                return reply.respond_with_error(Error::invalid_request());
            }
            close.queued = Some((args, reply));
            return Ok(());
        }
        if let Some(pending) = self.resumes.get(&id) {
            return reply.respond_with_error(match pending.phase {
                Phase::Preparing(_) => Error::invalid_request(),
                Phase::Cleaning(_) => busy(),
            });
        }
        if matches!(self.sessions.get(&id), Some(Slot::Loading(_)))
            || matches!(self.sessions.get(&id),Some(Slot::Ready(s)) if s.v2.switching.is_some())
            || !self.sessions.contains_key(&id)
                && self.sessions.len() + self.resumes.len() + self.creating >= 128
        {
            return reply.respond_with_error(busy());
        }
        let servers = match crate::mcp::v2_servers(
            std::mem::take(&mut args.mcp_servers),
            self.rpc.supports("mcp.temporary.stdio"),
        ) {
            Ok(servers) => servers,
            Err(e) => return reply.respond_with_error(e),
        };
        let staged = match self.mcp.stage(&id, servers) {
            Ok(mcp) => mcp,
            Err(error) => return reply.respond_with_error(error),
        };
        self.next_preparation += 1;
        let token = self.next_preparation;
        let cancel = reply.cancellation();
        let stop = CancellationToken::new();
        self.resumes.insert(
            id.clone(),
            Pending {
                token,
                reply,
                phase: Phase::Preparing(staged.clone()),
                stop: stop.clone(),
                held: Held::default(),
                actions: Vec::new(),
                replay: args.replay_from.is_some(),
            },
        );
        let rpc = self.rpc.clone();
        let replay = args.replay_from.is_some().then(|| Replay {
            outbox: self.outbox.clone(),
            incoming: self.incoming.clone(),
            generation: rpc.generation(),
            token,
        });
        self.spawn(async move {
            let result = tokio::select! {
                biased;
                _=stop.cancelled()=>Err(rpc::unavailable()),
                _=cancel.cancelled()=>Err(Error::request_cancelled()),
                result=async {
                    let ready=prepare(&rpc,&id,args,replay).await?;
                    step(staged.ensure(&id)).await?;
                    Ok(ready)
                }=>result,
            };
            Work::Resumed(id, token, result)
        });
        Ok(())
    }

    pub(super) fn abort_resumes(&mut self) -> Result<(), Error> {
        for (_, pending) in self.resumes.drain() {
            pending.abort(rpc::unavailable())?;
        }
        Ok(())
    }

    pub(super) async fn resume_cleaned(&mut self, id: &str, token: u64) -> Result<(), Error> {
        if self.resumes.get(id).is_none_or(|p| p.token != token) {
            return Ok(());
        }
        let pending = self.resumes.remove(id).unwrap();
        let Phase::Cleaning(error) = pending.phase else {
            unreachable!("cleanup follows a failed resume")
        };
        pending.stop.cancel();
        pending.reply.respond_with_error(error)?;
        if !self.sessions.contains_key(id) {
            if self
                .closing
                .get(id)
                .is_some_and(|c| c.method == "session.delete")
            {
                let id = id.to_owned();
                let rpc = self.rpc.clone();
                #[derive(Serialize)]
                #[serde(rename_all = "camelCase")]
                struct Delete<'a> {
                    session_id: &'a str,
                    require_inactive: bool,
                }
                let args = encode_native(Delete {
                    session_id: &id,
                    require_inactive: true,
                })?;
                self.spawn(async move {
                    let result = rpc.call("session.delete", args).await;
                    Work::Closed { id, result }
                });
                return Ok(());
            }
            return self.finish_close(id, Ok(()));
        }
        for (method, params) in pending.held.notices {
            self.deliver_notice(method, params).await?;
        }
        for action in pending.actions {
            self.action_v2(id.into(), action)?;
        }
        self.drive_v2(id.into())
    }

    pub(super) async fn finish_resume(
        &mut self,
        id: String,
        token: u64,
        result: Result<Box<Ready>, Error>,
    ) -> Result<(), Error> {
        if self
            .resumes
            .get(&id)
            .is_none_or(|pending| !pending.preparing(token))
        {
            return Ok(());
        }
        let mut pending = self.resumes.remove(&id).unwrap();
        pending.stop.cancel();
        let result = if !self.rpc.ready() {
            Err(rpc::unavailable())
        } else if pending.cancelled() || self.closing.contains_key(&id) {
            Err(Error::request_cancelled())
        } else if pending.replay
            && pending
                .held
                .notices
                .iter()
                .any(|(method, params)| default_changed(method, params))
        {
            Err(busy())
        } else {
            result
        };
        let Phase::Preparing(staged) = pending.phase else {
            unreachable!("only an open resume can finish preparation")
        };
        let ready = match result {
            Err(error) => {
                let closed = error
                    .data
                    .as_ref()
                    .is_some_and(|d| d["nativeAppError"] == "session_closed");
                if closed {
                    if let Some(Slot::Ready(mut s)) = self.sessions.remove(&id) {
                        s.v2.abandon()?;
                    }
                    self.release_interactions(&id);
                    self.mcp.forget(&id);
                    pending.reply.respond_with_error(self.missing(id.clone()))?;
                    return self.finish_close(&id, Ok(()));
                }
                let rpc = self.rpc.clone();
                let release = staged.release(&id);
                let detach = (!self.sessions.contains_key(&id))
                    .then(|| encode_native(SessionId { session_id: &id }))
                    .transpose()?;
                pending.phase = Phase::Cleaning(error);
                pending.stop = CancellationToken::new();
                let stop = pending.stop.clone();
                self.resumes.insert(id.clone(), pending);
                self.spawn(async move {
                    let cleanup = async {
                        let _ = tokio::time::timeout(Duration::from_secs(5), release).await;
                        if let Some(params) = detach
                            && !stop.is_cancelled()
                        {
                            let _ = step(rpc.call("session.detach", params)).await;
                        }
                    };
                    tokio::select! {
                        biased;
                        () = cleanup => {},
                        () = stop.cancelled() => {},
                    }
                    Work::ResumeCleaned(id, token)
                });
                return Ok(());
            }
            Ok(ready) => ready,
        };
        let retired = self.mcp.replace(&id, staged);
        self.tasks.spawn(retired);
        let Ready {
            snapshot: Snapshot {
                session, updates, ..
            },
            attached,
        } = *ready;
        let mut moved_idle = None;
        if let Some(Slot::Ready(previous)) = self.sessions.get_mut(&id) {
            if previous.projection.branch != session.projection.branch {
                moved_idle = previous.switch_v2();
            }
            previous.adopt(*session);
            previous.title_revision = None;
        } else {
            self.sessions.insert(id.clone(), Slot::Ready(session));
        }
        if pending.replay {
            self.update_v2(&id, Update::ReplayComplete(v2::ReplayComplete::new()))?;
        }
        for update in moved_idle.into_iter().chain(updates) {
            self.update_v2(&id, update)?;
        }
        for (method, params) in pending.held.notices {
            self.deliver_notice(method, params).await?;
        }
        let Some(Slot::Ready(s)) = self.sessions.get(&id) else {
            return pending.reply.respond_with_error(self.missing(id));
        };
        if !s.v2.activity.reported {
            self.update_v2(&id, s.snapshot(None))?;
        }
        let response = v2::ResumeSessionResponse::new()
            .config_options(s.config.v2_options())
            .available_commands(crate::commands::v2_commands(&s.config));
        if attached.title_revision > 0 {
            self.title(
                &id,
                attached.title,
                attached.title_revision,
                attached.title_source,
            )
            .await?;
        }
        pending.reply.respond(response)?;
        self.questions(&id);
        for action in pending.actions {
            self.action_v2(id.clone(), action)?;
        }
        self.drive_v2(id)
    }
}
