use super::*;
use dim_agent_types::{ContentBlock, InputBlock, InputMode, ToolContent, ToolContentBlock};
use prompts::subagents::Sent;
use tokio::sync::watch;
use tokio::time::{Instant, sleep, sleep_until};
use v2::{ContentBlock as Block, StateUpdate};

const BUFFER: usize = 4 * 1024 * 1024;
const LIMIT: usize = 1024 * 1024;
const MISSING: &str = "Part of this child session's history is unavailable.";
const CHANGED: &str = "This conversation changed. Reopen the parent session with a full replay.";
const OMITTED: &str = "[Content omitted: message too large.]";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Head {
    chain: Vec<Ancestor>,
    cwd: String,
    #[serde(flatten)]
    page: dim_client::wire::History,
}

#[derive(Default)]
struct Text {
    body: String,
    sent: usize,
    ended: bool,
    queued: bool,
    truncated: bool,
}

#[derive(Default)]
pub(super) struct Reader {
    root: String,
    member: String,
    pub(super) child: String,
    view: Box<Session>,
    path: Vec<Ancestor>,
    target: Vec<Ancestor>,
    queue: VecDeque<Update>,
    texts: HashMap<String, Text>,
    mail: HashMap<String, v2::SessionMessage>,
    silent: bool,
    refresh: bool,
    shown: bool,
    failures: u8,
    stopped: bool,
}

fn message(data: &dim_agent_types::InputMessageData) -> Option<(&str, String)> {
    let [InputBlock::Raw { text, .. }] = data.blocks.as_slice() else {
        return None;
    };
    let (attrs, body) = text
        .strip_prefix("<dim-agent-message ")?
        .split_once(">\nAgent ")?;
    let sender = attrs.split_once(" session=\"")?.1.strip_suffix('"')?;
    let (_, body) = body.split_once(":\n")?;
    let body = body.strip_suffix("\n</dim-agent-message>")?;
    Some((
        sender,
        body.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&"),
    ))
}

fn omit_images(result: &mut dim_agent_types::ToolResult) {
    if let ToolContent::Blocks(blocks) = &mut result.content {
        for block in blocks {
            if matches!(block, ToolContentBlock::Image { .. }) {
                *block = ToolContentBlock::Text {
                    text: UNAVAILABLE_IMAGE.into(),
                };
            }
        }
    }
}

impl Reader {
    fn new(root: &str, member: String, cwd: String, turn_ids: bool) -> Self {
        Self {
            root: root.into(),
            child: prompts::subagents::child_id(root, &member),
            member,
            view: Box::new(replay_session("", cwd, Config::default(), turn_ids, false)),
            ..Default::default()
        }
    }

    fn project(&mut self, mut event: Event, ancestor: bool) {
        match &mut event.content {
            EventContent::Input(data) => {
                if let Some((sender, body)) = message(data) {
                    let mut msg = v2::SessionMessage::new(event.id)
                        .recipient_session_id(v2::SessionId::new(self.child.clone()))
                        .content(vec![Block::Text(v2::TextContent::new(body))]);
                    if sender == self.root {
                        msg = msg.sender_session_id(v2::SessionId::new(self.root.clone()));
                    }
                    if data.mode.unwrap_or_default() == InputMode::Queue {
                        self.queue.push_back(Update::SessionMessage(msg));
                    } else {
                        self.mail.insert(msg.message_id.to_string(), msg);
                    }
                    return;
                }
                if let Some(user) = &mut data.user {
                    for b in &mut user.content {
                        if matches!(b, ContentBlock::Image { .. }) {
                            *b = ContentBlock::Text {
                                text: UNAVAILABLE_IMAGE.into(),
                            };
                        }
                    }
                }
            }
            EventContent::InputApplied(d) => {
                if let Some(msg) = self.mail.remove(&d.input_id) {
                    self.queue.push_back(Update::SessionMessage(msg));
                }
                if ancestor {
                    return;
                }
            }
            EventContent::InputDeleted(d) => {
                self.mail.remove(&d.input_id);
            }
            EventContent::ToolResult(d) => {
                for item in &mut d.results {
                    omit_images(&mut item.result);
                }
            }
            EventContent::ToolCompleted(d) => omit_images(&mut d.result),
            EventContent::ExecEnded(d) => omit_images(&mut d.result),
            EventContent::TurnEnd(_) | EventContent::ModelEnd(_) => {
                for t in self.texts.values_mut() {
                    t.ended = true;
                }
            }
            _ => {}
        }
        for update in self.view.project_v2(&event, &mut vec![]) {
            match &update {
                Update::AgentMessageChunk(c) | Update::AgentThoughtChunk(c) => {
                    let key = c.message_id.to_string();
                    let t = self.texts.entry(key).or_default();
                    if let Block::Text(b) = &c.content
                        && !t.truncated
                        && t.body.len() <= LIMIT
                    {
                        let end = b
                            .text
                            .ceil_char_boundary((LIMIT + 1 - t.body.len()).min(b.text.len()));
                        t.body.push_str(&b.text[..end]);
                    }
                    if t.truncated || std::mem::replace(&mut t.queued, true) {
                        continue;
                    }
                }
                Update::ToolCallUpdate(call) => {
                    self.view.v2.tools.observe(call, None);
                    let id = &call.tool_call_id;
                    if let Some(Update::ToolCallUpdate(first)) = self
                        .queue
                        .iter_mut()
                        .find(|u| matches!(u, Update::ToolCallUpdate(x) if &x.tool_call_id == id))
                    {
                        first.apply_update(call.clone());
                        continue;
                    }
                }
                Update::UserMessage(m) => {
                    if m.content.value().is_none()
                        && let Some(Update::UserMessage(first)) = self.queue.iter_mut().find(
                            |u| matches!(u, Update::UserMessage(x) if x.message_id == m.message_id),
                        )
                    {
                        first.meta = m.meta.clone();
                        continue;
                    }
                }
                Update::SessionMessage(_) => {}
                _ => continue,
            }
            self.queue.push_back(update);
        }
    }

    async fn read(
        &mut self,
        rpc: &Rpc,
        generation: u64,
        member: &rpc::Member,
        freeze: bool,
    ) -> Result<(), Error> {
        let mut first = None;
        if self.target.is_empty() {
            #[derive(Serialize)]
            #[serde(rename_all = "camelCase")]
            struct Start<'a> {
                session_id: &'a str,
                #[serde(skip_serializing_if = "Option::is_none")]
                limit: Option<u8>,
            }
            let id = Start {
                session_id: &self.member,
                limit: (freeze || !self.path.is_empty()).then_some(1),
            };
            let head: Head = rpc
                .child_page(generation, member, encode_native(id)?)
                .await?;
            let root = head.chain.first().ok_or_else(Error::internal_error)?;
            if let Some((leaf, parents)) = self.path.split_last() {
                if !head.chain.starts_with(parents)
                    || head
                        .chain
                        .get(parents.len())
                        .is_none_or(|s| s.branch != leaf.branch || s.cut < leaf.cut)
                {
                    self.stop(Some(CHANGED));
                    return Ok(());
                }
            } else {
                self.enter(&root.branch);
                first = Some(head.page);
            }
            if self.view.cwd != head.cwd {
                self.view.cwd = head.cwd;
                self.queue.push_back(Update::SubagentUpdate(
                    v2::SubagentUpdate::new(self.child.clone())
                        .cwd(v2::AbsolutePath::new(&self.view.cwd)),
                ));
            }
            self.view.projection.cwd = self.view.cwd.clone().into();
            self.target = head.chain;
            self.refresh = false;
        }
        let i = self.path.len() - 1;
        let segment = &self.target[i];
        let after = self.path[i].cut;
        let branch = &segment.branch;
        if after < segment.cut {
            let through = Some(segment.cut);
            let page = match first {
                Some(p) => p,
                None => {
                    let target = Target {
                        session_id: &self.member,
                        branch_id: branch,
                    };
                    let args = Page {
                        target,
                        after,
                        through,
                    };
                    rpc.child_page(generation, member, encode_native(args)?)
                        .await?
                }
            };
            let next = page
                .next(after, through)
                .map_err(cursor_error)?
                .unwrap_or(segment.cut);
            let events = self.view.v2.replay_events(branch, page.events)?;
            self.path[i].cut = next;
            self.failures = 0;
            for event in events {
                self.project(event, i + 1 < self.target.len());
            }
        }
        if self.path[i].cut == self.target[i].cut {
            if let Some(next) = self.target.get(i + 1) {
                self.enter(&next.branch.clone());
            } else {
                self.target.clear();
            }
        }
        Ok(())
    }

    fn enter(&mut self, branch: &str) {
        self.view.projection.enter_branch(branch);
        self.view.projection.inputs.clear();
        self.view.v2 = Default::default();
        self.mail.clear();
        self.path.push(Ancestor {
            branch: branch.into(),
            cut: 0,
        });
    }

    fn stop(&mut self, warning: Option<&str>) {
        self.stopped = true;
        self.queue.clear();
        if let Some(msg) = warning {
            self.queue.push_back(Update::Notice(v2::Notice::new(
                v2::NoticeSeverity::Warning,
                msg,
            )));
        }
    }

    async fn flush(&mut self, publisher: &Publisher) -> Result<(), Error> {
        let mut buffered = if !self.refresh && self.target.is_empty() {
            0
        } else {
            size(&self.queue)?
                + self
                    .texts
                    .values()
                    .filter(|t| t.queued)
                    .map(|t| t.body.len())
                    .sum::<usize>()
        };
        while let Some(mut update) = self.queue.front().cloned() {
            let cwd = matches!(update, Update::SubagentUpdate(_));
            let thought = matches!(update, Update::AgentThoughtChunk(_));
            let pending = (self.refresh || !self.target.is_empty()) && buffered <= BUFFER;
            if buffered > BUFFER {
                buffered = buffered.saturating_sub(size(&update)?);
            }
            let mut text = None;
            match &mut update {
                Update::AgentThoughtChunk(c) | Update::AgentMessageChunk(c) => {
                    let t = self.texts.get_mut(c.message_id.0.as_ref()).unwrap();
                    buffered = buffered.saturating_sub(t.body.len());
                    if pending && !t.ended {
                        break;
                    }
                    if t.sent != 0 && size(&t.body)? + size(&self.child)? + 512 > LIMIT {
                        t.sent = 0;
                    }
                    c.content = Block::Text(v2::TextContent::new(&t.body[t.sent..]));
                    if t.sent == 0 {
                        update = complete(
                            c.message_id.clone(),
                            thought,
                            vec![c.content.clone()],
                            c.meta.clone(),
                        );
                    }
                    text = Some(t);
                }
                Update::ToolCallUpdate(c) if pending && !prompts::tools::terminal(c) => break,
                _ => {}
            }
            if !self.silent || cwd || matches!(update, Update::Notice(_)) {
                let dest = if cwd { &self.root } else { &self.child };
                let mut frame = Encoded::child(dest, update)?;
                if frame.size > LIMIT {
                    let update = &mut frame.notification.update;
                    let blocks = match update {
                        Update::UserMessage(m) => Some(&mut m.content),
                        Update::SessionMessage(m) => Some(&mut m.content),
                        Update::AgentMessage(m) => Some(&mut m.content),
                        Update::AgentThought(m) => Some(&mut m.content),
                        Update::ToolCallUpdate(c) => {
                            let mut small =
                                v2::ToolCallUpdate::new(c.tool_call_id.clone()).title(OMITTED);
                            small.kind = c.kind.clone();
                            small.status = c.status.clone();
                            *c = small;
                            None
                        }
                        _ => None,
                    };
                    if let Some(MaybeUndefined::Value(blocks)) = blocks {
                        let mut body = blocks
                            .iter()
                            .filter_map(|b| match b {
                                Block::Text(t) => Some(t.text.as_str()),
                                _ => None,
                            })
                            .collect::<String>();
                        let budget = LIMIT.saturating_sub(
                            frame.size.saturating_sub(size(&body)?) + OMITTED.len(),
                        );
                        while !body.is_empty() && size(&body)? > budget {
                            body.truncate(body.floor_char_boundary(body.len() * 9 / 10));
                        }
                        body.push_str(OMITTED);
                        *blocks = vec![Block::Text(v2::TextContent::new(body))];
                    }
                    if let Some(t) = &mut text {
                        t.truncated = true;
                    }
                    frame = Encoded::child(dest, frame.notification.update)?;
                    if frame.size > LIMIT {
                        self.stop(Some(MISSING));
                        continue;
                    }
                }
                publisher.send(&self.root, frame, None).await?;
                self.shown |= !cwd;
            }
            if let Some(t) = text {
                if !self.silent {
                    t.sent = t.body.len();
                }
                t.queued = false;
            }
            self.queue.pop_front();
        }
        self.texts.retain(|_, t| !t.ended || t.queued);
        Ok(())
    }

    async fn scan(&mut self, rpc: &Rpc, pass: Pass<'_>) -> Result<(), Error> {
        let mut fresh = matches!(pass, Pass::Replay(_));
        let owner = rpc.child_owner(&self.child);
        loop {
            if self.stopped {
                return match pass {
                    Pass::Live(p) => self.flush(p).await,
                    _ => Ok(()),
                };
            }
            let result = match owner.owned.get() {
                Some(false) => {
                    self.stop(None);
                    return Ok(());
                }
                Some(true) => {
                    let generation = match pass {
                        Pass::Head(generation) => {
                            if !self.path.is_empty() {
                                return Ok(());
                            }
                            generation
                        }
                        Pass::Replay(p) | Pass::Live(p) => {
                            self.flush(p).await?;
                            if !self.refresh {
                                if self.target.is_empty() && !self.path.is_empty() {
                                    self.silent = false;
                                }
                                if fresh && self.target.is_empty() {
                                    return Ok(());
                                }
                            }
                            p.generation
                        }
                    };
                    let head = self.target.is_empty();
                    let page = self
                        .read(rpc, generation, &owner, matches!(pass, Pass::Head(_)))
                        .await;
                    fresh |= head && page.is_ok();
                    page
                }
                None => {
                    if !enabled(rpc) {
                        self.stop(None);
                        return Ok(());
                    }
                    let connection = rpc.clone();
                    let member = self.member.clone();
                    rpc.child_request(async move { close::record(&connection, &member).await })
                        .await
                        .map(|record| {
                            let owned = record.is_some_and(|r| {
                                r.origin.as_deref() == Some("internal")
                                    && r.parent_session_id.as_ref() == Some(&self.root)
                            });
                            let _ = owner.owned.set(owned);
                        })
                }
            };
            if let Err(e) = result {
                let code = e.data.as_ref().and_then(|d| d["nativeAppError"].as_str());
                self.failures += u8::from(rpc.ready());
                let permanent = [
                    "session_not_found",
                    "session_closed",
                    "permission_denied",
                    "history_too_large",
                ];
                if self.failures >= 30
                    || e.code == agent_client_protocol::ErrorCode::METHOD_NOT_FOUND
                    || code.is_some_and(|c| permanent.contains(&c))
                {
                    self.stop(self.shown.then_some(MISSING));
                } else {
                    sleep(Duration::from_secs(1)).await;
                }
            }
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) struct Mode {
    active: Option<bool>,
    replay: u64,
}

pub(in crate::gateway) type Signal = watch::Receiver<Mode>;

#[derive(Default)]
pub(in crate::gateway) struct Follower {
    pub(in crate::gateway) tx: Option<watch::Sender<Mode>>,
    seed: Option<Box<Reader>>,
    pub(super) silent: bool,
    stopped: bool,
    active: bool,
    idle: Option<v2::SubagentUpdate>,
}

impl Session {
    pub(super) fn accept_readers(&mut self, readers: &mut HashMap<String, Box<Reader>>) {
        if let Some(map) = &mut self.followers {
            for (child, reader) in readers.drain() {
                let f = map.entry(child).or_default();
                f.tx = None;
                f.stopped = reader.stopped;
                f.seed = Some(reader);
            }
        }
    }
}

pub(super) fn enabled(rpc: &Rpc) -> bool {
    rpc.supports(rpc::STATIC) && rpc.supports("session.catalog.sessionIds")
}

pub(super) fn hold(map: &mut HashMap<String, Follower>, sent: &Sent) -> bool {
    match sent {
        Sent::Child(id, Update::StateUpdate(StateUpdate::Idle(_))) => {
            !map.get(id).is_some_and(|f| f.stopped)
        }
        Sent::Parent(Update::SubagentUpdate(sub)) => {
            let f = map.entry(sub.session_id.to_string()).or_default();
            let Some(state) = sub.state.value() else {
                return false;
            };
            f.active = !matches!(state, StateUpdate::Idle(_));
            f.idle = (!f.active && !f.stopped).then(|| sub.clone());
            if let Some(tx) = &f.tx {
                tx.send_modify(|_| {});
            }
            f.idle.is_some()
        }
        _ => false,
    }
}

impl Gateway {
    pub(in crate::gateway) fn caught(
        &mut self,
        root: String,
        child: String,
        rx: Signal,
        stopped: bool,
    ) -> Result<(), Error> {
        if matches!(rx.has_changed(), Ok(false))
            && !self.closing.contains_key(&root)
            && !self.resumes.contains_key(&root)
            && let Some(Slot::Ready(s)) = self.sessions.get_mut(&root)
            && let Some(f) = s.followers.as_mut().and_then(|m| m.get_mut(&child))
        {
            f.stopped = stopped;
            let Some(sub) = f.idle.take() else {
                return Ok(());
            };
            s.send_child_update(
                &self.cx,
                &self.outbox,
                &child,
                Update::StateUpdate(sub.state.value().unwrap().clone()),
            )?;
            s.send_update(&self.cx, &self.outbox, &root, Update::SubagentUpdate(sub))?;
        }
        Ok(())
    }

    pub(in crate::gateway) fn follow_children(&mut self) {
        if self.protocol != ProtocolVersion::V2 {
            return;
        }
        let online = self.rpc.ready() && !self.recovering;
        for (root, slot) in &mut self.sessions {
            let Slot::Ready(s) = slot else { continue };
            if s.followers.is_none() && enabled(&self.rpc) {
                s.followers = Some(HashMap::new());
            }
            let Some(map) = &mut s.followers else {
                continue;
            };
            let awake = online
                && !self.resumes.contains_key(root)
                && !self.closing.contains_key(root)
                && s.v2.switching.is_none()
                && s.removal.is_none();
            for (member, child) in s.v2.subagents.announced() {
                let f = match map.get_mut(child) {
                    Some(f) => f,
                    None => map.entry(child.clone()).or_default(),
                };
                let active = awake.then_some(f.active);
                if let Some(tx) = &f.tx {
                    tx.send_if_modified(|mode| {
                        let previous = *mode;
                        mode.active = active;
                        if let Some(pending) = self.resumes.get(root).filter(|p| p.replay) {
                            mode.replay = pending.token;
                        }
                        *mode != previous
                    });
                    continue;
                }
                let (tx, rx) = watch::channel(Mode { active, replay: 0 });
                f.tx = Some(tx);
                let reader = f.seed.take().map(|r| *r).unwrap_or_else(|| {
                    let mut reader = Reader::new(root, member.clone(), s.cwd.clone(), s.turn_ids);
                    reader.silent = f.silent;
                    reader
                });
                let p = Publisher {
                    outbox: self.outbox.clone(),
                    incoming: self.incoming.clone(),
                    generation: self.rpc.generation(),
                    source: Source::Child(rx.clone()),
                };
                self.tasks.spawn(reader.follow(self.rpc.clone(), p, rx));
            }
        }
    }
}

impl Reader {
    async fn follow(mut self, rpc: Rpc, mut p: Publisher, mut rx: Signal) {
        let mut replay = 0;
        loop {
            let mode = *rx.borrow_and_update();
            if replay != mode.replay {
                replay = mode.replay;
                if !self.silent {
                    self.target.clear();
                    self.refresh = !self.path.is_empty() && !self.stopped;
                }
                for text in self.texts.values_mut() {
                    text.sent = 0;
                }
            }
            p.generation = rpc.generation();
            p.source = Source::Child(rx.clone());
            let ticket = rx.clone();
            let poll = async {
                let Some(active) = mode.active else {
                    return false;
                };
                let before = self.path.last().cloned();
                if self.scan(&rpc, Pass::Live(&p)).await.is_err() {
                    return true;
                }
                self.silent = false;
                let open = self.view.projection.turn.is_some() && !self.stopped;
                if self.stopped || !active && !open {
                    let done =
                        Work::Caught(self.root.clone(), self.child.clone(), ticket, self.stopped);
                    let _ = p
                        .incoming
                        .send(Incoming::Work(p.generation, Box::new(done)))
                        .await;
                } else if !active && open && before.as_ref() == self.path.last() {
                    self.failures += 1;
                    if self.failures >= 30 {
                        self.stop(Some(MISSING));
                    }
                }
                !self.stopped && (active || open || !self.view.background().is_empty())
                    || !self.queue.is_empty()
            };
            let tick = async {
                if poll.await {
                    sleep(Duration::from_secs(1)).await;
                } else {
                    std::future::pending().await
                }
            };
            tokio::select! {
                biased;
                () = tick => {}
                changed = rx.changed() => if changed.is_err() { return; }
            }
        }
    }
}

enum Pass<'a> {
    Head(u64),
    Replay(&'a Publisher),
    Live(&'a Publisher),
}

#[derive(Default)]
pub(super) struct Resume {
    pub(super) previous: HashMap<String, Option<String>>,
    pub(super) stop: CancellationToken,
}

impl Reader {
    async fn scan_until(
        &mut self,
        rpc: &Rpc,
        pass: Pass<'_>,
        stop: &CancellationToken,
        deadline: Instant,
    ) -> Result<bool, Error> {
        tokio::select! {
            biased;
            () = stop.cancelled() => Ok(false),
            () = sleep_until(deadline) => Ok(false),
            result = self.scan(rpc,pass) => result.map(|()|true),
        }
    }
}

impl Resume {
    pub(super) async fn cold(
        self,
        rpc: &Rpc,
        root: &str,
        s: &Session,
    ) -> HashMap<String, Box<Reader>> {
        let mut readers: Vec<_> =
            s.v2.subagents
                .member_ids()
                .filter(|id| !self.previous.contains_key(*id))
                .map(|id| Box::new(Reader::new(root, id.clone(), s.cwd.clone(), s.turn_ids)))
                .collect();
        tokio::select! {
            _ = self.stop.cancelled() => {}
            _ = sleep(Duration::from_secs(2)) => {}
            _ = futures_util::future::join_all(readers.iter_mut()
                .map(|reader|reader.scan(rpc, Pass::Head(rpc.generation())))) => {}
        }
        readers
            .into_iter()
            .map(|mut r| {
                r.silent = true;
                (r.child.clone(), r)
            })
            .collect()
    }
}

impl Publisher {
    pub(super) async fn replay_children(
        &self,
        rpc: &Rpc,
        root: &str,
        s: &mut Session,
        order: HashMap<String, usize>,
        replayed: &mut HashMap<String, Option<String>>,
        stop: CancellationToken,
    ) -> Result<(), Error> {
        let deadline = Instant::now() + Duration::from_secs(15);
        for update in s.v2.subagents.announce_pending(replayed) {
            self.emit(root, update, None).await?;
        }
        let mut readers: Vec<_> =
            s.v2.subagents
                .announced()
                .map(|(member, _)| {
                    Box::new(Reader::new(root, member.clone(), s.cwd.clone(), s.turn_ids))
                })
                .collect();
        readers.sort_by_key(|r| order.get(&r.child).copied().unwrap_or(usize::MAX));
        let count = readers.len();
        let (tx, mut ready) = tokio::sync::mpsc::unbounded_channel();
        let start = futures_util::future::try_join_all(readers.into_iter().map(|mut reader| {
            let tx = &tx;
            let stop = &stop;
            async move {
                reader
                    .scan_until(rpc, Pass::Head(self.generation), stop, deadline)
                    .await?;
                let _ = tx.send(reader);
                Ok::<_, Error>(())
            }
        }));
        let deliver = async {
            for _ in 0..count {
                let mut reader = ready.recv().await.ok_or_else(Error::internal_error)?;
                if !reader
                    .scan_until(rpc, Pass::Replay(self), &stop, deadline)
                    .await?
                    && !reader.stopped
                {
                    reader.silent = true;
                    reader.queue.push_front(Update::Notice(v2::Notice::new(
                        v2::NoticeSeverity::Warning,
                        MISSING,
                    )));
                }
                let mut marker = Encoded::child(
                    &reader.child,
                    Update::ReplayComplete(v2::ReplayComplete::new()),
                )?;
                marker.handoff = Some(reader);
                self.send(root, marker, None).await?;
            }
            Ok(())
        };
        tokio::try_join!(start, deliver)?;
        Ok(())
    }
}
