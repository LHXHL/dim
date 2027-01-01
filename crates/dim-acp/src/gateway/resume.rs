mod children;
use super::*;
pub(super) use children::{Follower, Signal};
use dim_client::wire::BranchDirectory;
use prompts::InteractionChange;
use std::{collections::VecDeque, time::Duration};
use v2::SessionUpdate as Update;

pub(super) const UPDATE_OVERHEAD_BYTES: usize = 128;
const HELD_COUNT: usize = 4096;
const HELD_BYTES: usize = 8 * 1024 * 1024;

#[derive(PartialEq, Default)]
pub(super) enum ConfigDelivery {
    #[default]
    Live,
    Held,
    Changed,
}

pub(super) type Request = (v2::ResumeSessionRequest, Option<String>);

pub(super) struct Pending {
    pub(super) token: u64,
    reply: Responder,
    phase: Phase,
    stop: CancellationToken,
    child_stop: CancellationToken,
    pub(super) held: Held,
    replay: bool,
    changing_setup: bool,
    has_directories: bool,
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

    pub(super) fn child_warning(&mut self, child: String, request: std::sync::Weak<str>) {
        self.held.bytes += child.len();
        self.held
            .output
            .push_back(Output::ChildWarning(child, request));
    }

    pub(super) fn update(&mut self, update: Update, sequence: Option<u64>) -> Result<(), Error> {
        self.held.bytes += size(&update)?;
        self.held.output.push_back(match (sequence, update) {
            (Some(seq), Update::ToolCallUpdate(tool)) => Output::Tool(seq, Box::new(tool)),
            (Some(seq), Update::CompactionUpdate(compaction)) => {
                Output::Compaction(seq, Box::new(compaction))
            }
            (_, update) => Output::Update(Box::new(update)),
        });
        Ok(())
    }

    pub(super) fn live(
        &mut self,
        s: &mut Session,
        interactions: &mut HashMap<String, Interaction>,
        method: &str,
        params: &Value,
        images: &mut Vec<(String, prompts::ImageRead)>,
    ) -> Result<bool, Error> {
        if !matches!(method, "session.event" | "session.display") {
            return Ok(false);
        }
        let notice = decode_event(method, params)?;
        let seq = notice.event.sequence;
        match &notice.event.content {
            EventContent::BranchDefault(change) if notice.branch_id == ROOT_BRANCH_ID => {
                if seq > s.v2.default_through {
                    s.v2.default_through = seq;
                    s.v2.observe_default(&change.branch);
                    s.v2.select_branch(&change.branch, seq);
                    s.v2.switch_pending = true;
                }
                return Ok(true);
            }
            EventContent::Configuration(_) | EventContent::PermissionChanged(_) => {
                return Ok(false);
            }
            _ => {}
        }
        if let Some(scope) = &mut s.usage_scope
            && let Some(update) = scope.event(&notice)
        {
            self.held.bytes += size(&update)?;
            self.held.output.push_back(Output::Usage(update));
        }
        Gateway::observe_interactions(s, interactions, &notice, true);
        s.v2.event(&notice)?;
        let current = notice.branch_id == s.projection.branch && seq > s.received_through();
        let updates = if current {
            s.v2.delivery.through = Some(seq);
            s.activity_v2(&notice.event, images)
        } else {
            s.tool_updates(
                &notice.event,
                if !matches!(
                    notice.event.content,
                    EventContent::TurnEnd(_) | EventContent::TurnStart(_)
                ) {
                    prompts::tools::View::Tracked(&notice.branch_id)
                } else {
                    prompts::tools::View::Switching(&notice.branch_id)
                },
                images,
            )
        };
        let state = if current {
            s.interaction_update(
                &notice.session_id,
                interactions,
                InteractionChange::Event(&notice.event.content),
            )
        } else {
            None
        };
        let updates_first = matches!(
            &notice.event.content,
            EventContent::CompactionStart(_)
                | EventContent::Compaction(_)
                | EventContent::CompactionSummary(_)
        );
        let before_updates = self.held.output.len();
        if updates_first {
            for update in updates.into_iter().chain(state) {
                self.update(update, Some(seq))?;
            }
        } else {
            for update in state.into_iter().chain(updates) {
                self.update(update, Some(seq))?;
            }
        }
        if matches!(
            notice.event.content,
            EventContent::CollaborationRequest(_)
                | EventContent::CollaborationDelivered(_)
                | EventContent::CollaborationResult(_)
        ) && (current
            || matches!(
                notice.event.content,
                EventContent::CollaborationDelivered(_) | EventContent::CollaborationResult(_)
            ))
        {
            self.held.bytes += size(params)?;
            self.held.output.push_back(Output::SubagentEvent(
                current,
                notice.branch_id,
                Box::new(notice.event),
            ));
            return Ok(true);
        }
        if !current {
            return Ok(true);
        }
        self.held.bytes += size(params)?;
        if matches!(
            notice.event.content,
            EventContent::TurnEnd(_)
                | EventContent::Input(_)
                | EventContent::InputApplied(_)
                | EventContent::InputConsumed(_)
                | EventContent::InputDeleted(_)
                | EventContent::Text(_)
                | EventContent::Thinking(_)
                | EventContent::ToolUseStart(_)
                | EventContent::ToolUse(_)
                | EventContent::ModelStart(_)
                | EventContent::StopInterrupt
                | EventContent::ModelEnd(_)
        ) {
            let at = if matches!(notice.event.content, EventContent::TurnEnd(_)) {
                before_updates
            } else {
                self.held.output.len()
            };
            self.held.output.insert(
                at,
                Output::Content(Box::new(notice.event), s.projection.turn.clone()),
            );
        }
        Ok(true)
    }

    pub(super) fn hold_member_approval(&mut self, ready: Box<MemberApprovalReady>) {
        self.held.output.push_back(Output::MemberApproval(ready));
    }

    pub(super) fn cancelled(&self) -> bool {
        self.reply.cancellation().is_cancelled()
    }
}

enum Output {
    Notice(String, Value),
    Image(CancellationToken, Encoded),
    Content(Box<Event>, Option<String>),
    SubagentEvent(bool, String, Box<Event>),
    ChildWarning(String, std::sync::Weak<str>),
    Usage(Value),
    Tool(u64, Box<v2::ToolCallUpdate>),
    Compaction(u64, Box<v2::CompactionUpdate>),
    Update(Box<Update>),
    MemberApproval(Box<MemberApprovalReady>),
}

#[derive(Default)]
pub(super) struct Held {
    readers: HashMap<String, Box<children::Reader>>,
    replayed: Option<Shown>,
    output: VecDeque<Output>,
    bytes: usize,
    pub(super) live: prompts::Live,
}

pub(super) fn size(value: &impl Serialize) -> Result<usize, Error> {
    serde_json::to_vec(value)
        .map(|v| v.len())
        .map_err(|_| Error::internal_error())
}

#[derive(Clone)]
struct HeldTitle {
    title: Option<String>,
    revision: u64,
    source: Option<String>,
}

impl HeldTitle {
    fn from_notice(params: &Value) -> Option<Self> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Data {
            title: Option<String>,
            title_revision: u64,
            title_source: Option<String>,
        }
        let data: Data = serde_json::from_value(params.get("data")?.clone()).ok()?;
        Some(Self {
            title: data.title,
            revision: data.title_revision,
            source: data.title_source,
        })
    }

    fn update(slot: &mut Option<Self>, next: Self) {
        if next.revision > 0 && slot.as_ref().is_none_or(|old| next.revision > old.revision) {
            *slot = Some(next);
        }
    }
}

fn is_title_notice(method: &str, params: &Value) -> bool {
    method == "session.notice" && params["source"] == "SessionStore" && params["kind"] == "title"
}

impl Held {
    fn start_replay(&mut self, session: Option<&Session>) -> &mut Shown {
        self.replayed.get_or_insert_with(|| Shown {
            tools: session
                .into_iter()
                .flat_map(|s| s.v2.delivery.shown.tools.keys())
                .map(|id| (id.clone(), None))
                .collect(),
            last: session.and_then(|s| s.v2.delivery.shown.last.clone()),
            ..Shown::default()
        })
    }

    fn take_title(&mut self) -> Option<HeldTitle> {
        let mut latest = None;
        let mut i = 0;
        while i < self.output.len() {
            let is_title = matches!(
                &self.output[i],
                Output::Notice(method, params) if is_title_notice(method, params)
            );
            if is_title {
                if let Some(Output::Notice(_, params)) = self.output.remove(i) {
                    if let Ok(bytes) = size(&params) {
                        self.bytes = self.bytes.saturating_sub(bytes);
                    }
                    if let Some(title) = HeldTitle::from_notice(&params) {
                        HeldTitle::update(&mut latest, title);
                    }
                }
            } else {
                i += 1;
            }
        }
        latest
    }

    pub(super) fn settle(&mut self, params: &Value) -> Result<(), Error> {
        while let Some(i) = self.output.iter().position(|item| match item {
            Output::Notice(method, request) => {
                method == "approval.request"
                    && request["branchId"] == params["branchId"]
                    && request["requestId"] == params["requestId"]
            }
            Output::MemberApproval(ready) => {
                ready.approval.branch_id == params["branchId"].as_str().unwrap_or_default()
                    && ready.approval.request_id == params["requestId"].as_str().unwrap_or_default()
            }
            _ => false,
        }) {
            if let Some(Output::Notice(_, request)) = self.output.remove(i) {
                self.bytes -= size(&request)?;
            }
        }
        Ok(())
    }

    fn fits(&self, bytes: usize, count: usize) -> bool {
        self.bytes + bytes <= HELD_BYTES && self.output.len() + count <= HELD_COUNT
    }

    pub(super) fn push(&mut self, method: &str, params: &Value) -> Result<bool, Error> {
        let bytes = size(params)?;
        if is_title_notice(method, params)
            && let Some(pos) = self
                .output
                .iter()
                .position(|item| matches!(item, Output::Notice(m, p) if is_title_notice(m, p)))
        {
            let next_rev = params["data"]["titleRevision"].as_u64().unwrap_or(0);
            if let Output::Notice(_, prev) = &mut self.output[pos] {
                let prev_rev = prev["data"]["titleRevision"].as_u64().unwrap_or(0);
                if next_rev <= prev_rev {
                    return Ok(true);
                }
                let total = self.bytes + bytes - size(prev)?;
                if total > HELD_BYTES {
                    return Ok(false);
                }
                *prev = params.clone();
                self.bytes = total;
                return Ok(true);
            }
        }
        if method == "session.model.progress"
            && let Some(Output::Notice(last, prev)) = self.output.back_mut()
            && last == method
            && ["branchId", "requestId", "textOffset"]
                .iter()
                .all(|k| prev[*k] == params[*k])
        {
            let total = self.bytes + bytes - size(prev)?;
            if total > HELD_BYTES {
                return Ok(false);
            }
            *prev = params.clone();
            self.bytes = total;
            return Ok(true);
        }
        if !self.fits(bytes, 1) {
            return Ok(false);
        }
        self.bytes += bytes;
        self.output
            .push_back(Output::Notice(method.into(), params.clone()));
        Ok(true)
    }
}

#[derive(Default)]
pub(super) struct Switch {
    reconnect: Option<Reconnect>,
    token: u64,
    pub(super) held: Held,
    deferred: Option<Box<SyncResult>>,
    stale: bool,
    pub(super) refresh: bool,
    pub(super) post_fork: bool,
    moved: bool,
}

#[derive(Clone, Copy)]
enum Reconnect {
    Attach(bool),
    History(Option<u64>),
}

pub(crate) enum SyncResult {
    Attached(Box<Attached>, String, u64, Vec<PendingQuestions>),
    History(
        VecDeque<Event>,
        u64,
        Option<u64>,
        prompts::tools::Interrupted,
    ),
    Live,
    Snapshot(Snapshot),
}

#[derive(Default)]
pub(super) struct Shown {
    pub(super) messages: HashSet<String>,
    compactions: HashMap<String, v2::CompactionStatus>,
    pub(super) tools: HashMap<String, Option<(u64, v2::ToolCallUpdate)>>,
    last: Option<v2::StateUpdate>,
}

impl Shown {
    fn duplicate(&self, update: &Update) -> bool {
        match update {
            Update::UserMessage(m) if m.content.is_value() => {
                self.messages.contains(m.message_id.0.as_ref())
            }
            Update::CompactionUpdate(c) => self
                .compactions
                .get(c.compaction_id.0.as_ref())
                .is_some_and(|last| {
                    Some(last) == c.status.value() || *last != v2::CompactionStatus::InProgress
                }),
            _ => false,
        }
    }

    pub(super) fn card(&self, id: &str) -> Option<&(u64, v2::ToolCallUpdate)> {
        self.tools.get(id).and_then(Option::as_ref)
    }

    pub(super) fn background(&self) -> &[v2::BackgroundWork] {
        self.last
            .as_ref()
            .and_then(v2::StateUpdate::background)
            .unwrap_or_default()
    }
}

#[derive(Default)]
pub(super) struct Delivery {
    pub(super) shown: Shown,
    frames: VecDeque<Encoded>,
    through: Option<u64>,
    replay_markers: Option<HashSet<String>>,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Exit {
    Partial,
    Replay,
    Switch,
    Live,
    Settled,
    Close,
}

impl Session {
    pub(super) fn reconcile_v2(&mut self, exit: Exit) -> Vec<Update> {
        let shown = &self.v2.delivery.shown;
        let mut updates = self.v2.tools.reconcile(
            &self.projection.branch,
            self.projection.turn.as_deref(),
            shown,
            exit,
            self.turn_ids,
        );
        if exit != Exit::Close {
            updates.retain(|u| match u {
                Update::ToolCallUpdate(c) => {
                    !self.images.reads.contains_key(c.tool_call_id.0.as_ref())
                }
                _ => true,
            });
        }
        for (id, status) in &shown.compactions {
            if *status == v2::CompactionStatus::InProgress
                && let Some(end) = self.v2.compactions.get(id)
                && end.status.value() != Some(status)
            {
                updates.push(Update::CompactionUpdate(end.clone()));
            }
        }
        if exit != Exit::Close {
            updates.extend(
                self.active_compactions((exit == Exit::Live).then_some(self.projection.through))
                    .into_iter()
                    .filter(|u| !shown.duplicate(u)),
            );
        }
        updates
    }

    pub(super) fn received_through(&self) -> u64 {
        self.v2.delivery.through.unwrap_or(self.projection.through)
    }

    pub(super) fn finish_image(
        &mut self,
        cx: &ConnectionTo<Client>,
        outbox: &Outbox,
        id: &str,
        key: &str,
    ) -> Result<(), Error> {
        if self.images.reads.remove(key).is_some()
            && self.images.waiting.remove(key)
            && self.images.waiting.is_empty()
            && let Some(idle) = self.deferred_idle()
        {
            self.send_update(cx, outbox, id, idle)?;
        }
        Ok(())
    }

    fn prepare_card(
        &mut self,
        cx: &ConnectionTo<Client>,
        outbox: &Outbox,
        id: &str,
        call: &mut v2::ToolCallUpdate,
    ) -> Result<bool, Error> {
        let shown = &self.v2.delivery.shown;
        if shown.card(&call.tool_call_id.0).is_some()
            || self.v2.tools.first(&self.projection.branch, call, shown)
        {
            return Ok(true);
        }
        if prompts::tools::terminal(call) {
            self.v2.tools.observe(call, None);
            self.finish_image(cx, outbox, id, &call.tool_call_id.0)?;
        }
        Ok(false)
    }

    pub(super) fn send_update(
        &mut self,
        cx: &ConnectionTo<Client>,
        outbox: &Outbox,
        id: &str,
        mut update: Update,
    ) -> Result<(), Error> {
        if let Update::ToolCallUpdate(call) = &mut update
            && !self.prepare_card(cx, outbox, id, call)?
        {
            return Ok(());
        }
        if self.v2.delivery.shown.duplicate(&update) {
            return Ok(());
        }
        if matches!(&update, Update::StateUpdate(_)) {
            self.v2.activity.reported = true;
        }
        self.publish_update(cx, outbox, outbox.encode_update(id, update)?)
    }

    fn send_cancellation_warnings(
        &mut self,
        cx: &ConnectionTo<Client>,
        outbox: &Outbox,
        id: &str,
    ) -> Result<(), Error> {
        if self.removal.is_none() {
            let recovering = self
                .v2
                .switching
                .as_ref()
                .is_some_and(|s| s.reconnecting() || s.refresh);
            for _ in 0..self.v2.take_cancellation_warnings(recovering) {
                self.send_update(cx, outbox, id, prompts::cancellation_warning())?;
            }
        }
        Ok(())
    }

    pub(super) fn send_child_update(
        &mut self,
        cx: &ConnectionTo<Client>,
        outbox: &Outbox,
        id: &str,
        update: Update,
    ) -> Result<(), Error> {
        self.publish_update(cx, outbox, outbox.encode_child(id, update)?)
    }

    pub(super) fn send_subagent(
        &mut self,
        cx: &ConnectionTo<Client>,
        outbox: &Outbox,
        root: &str,
        sent: prompts::subagents::Sent,
    ) -> Result<(), Error> {
        if let Some(followers) = &mut self.followers
            && children::hold(followers, &sent)
        {
            if let prompts::subagents::Sent::Parent(Update::SubagentUpdate(sub)) = sent
                && let MaybeUndefined::Value(capabilities) = sub.capabilities
            {
                let update = v2::SubagentUpdate::new(sub.session_id).capabilities(capabilities);
                self.send_update(cx, outbox, root, Update::SubagentUpdate(update))?;
            }
            return Ok(());
        }
        match sent {
            prompts::subagents::Sent::Parent(update) => {
                let marker = self
                    .v2
                    .delivery
                    .replay_markers
                    .as_mut()
                    .and_then(|markers| match &update {
                        Update::SubagentUpdate(sub) => {
                            let child = sub.session_id.to_string();
                            markers.insert(child.clone()).then_some(child)
                        }
                        _ => None,
                    });
                self.send_update(cx, outbox, root, update)?;
                if let Some(child) = marker {
                    self.send_child_update(
                        cx,
                        outbox,
                        &child,
                        Update::ReplayComplete(v2::ReplayComplete::new()),
                    )?;
                }
                Ok(())
            }
            prompts::subagents::Sent::Child(id, update) => {
                self.send_child_update(cx, outbox, &id, update)
            }
        }
    }

    fn publish_update(
        &mut self,
        cx: &ConnectionTo<Client>,
        outbox: &Outbox,
        data: Encoded,
    ) -> Result<(), Error> {
        if self.v2.switching.as_ref().is_some_and(Switch::reconnecting)
            && (!self.v2.delivery.frames.is_empty() || !outbox.replay_fits(data.size))
        {
            self.v2.delivery.frames.push_back(data);
            return Ok(());
        }
        data.publish(cx, outbox, Some(self), None)
    }

    fn flush_delivery(
        &mut self,
        cx: &ConnectionTo<Client>,
        outbox: &Outbox,
    ) -> Result<bool, Error> {
        while let Some(data) = self.v2.delivery.frames.front() {
            if !outbox.replay_fits(data.size) {
                return Ok(false);
            }
            self.v2
                .delivery
                .frames
                .pop_front()
                .unwrap()
                .publish(cx, outbox, Some(self), None)?;
        }
        let delivery = &mut self.v2.delivery;
        if let Some(through) = delivery.through.take() {
            self.projection.through = through;
        }
        Ok(true)
    }

    pub(super) fn delivered_through(&mut self, seq: u64) {
        if self.v2.delivery.frames.is_empty() {
            self.projection.through = seq;
        } else {
            self.v2.delivery.through = Some(seq);
        }
    }
}

impl Switch {
    pub(super) fn closed(&self) -> bool {
        matches!(self.held.output.back(), Some(Output::Notice(method, _)) if method == "session.closed")
    }
    pub(super) fn reconnecting(&self) -> bool {
        self.reconnect.is_some()
    }
}

impl prompts::State {
    pub(super) fn hold_switch_member_approval(&mut self, ready: Box<MemberApprovalReady>) {
        let switch = self.switching.get_or_insert_default();
        switch.held.output.push_back(Output::MemberApproval(ready));
    }

    pub(super) fn hold_switch(&mut self, method: &str, params: &Value) -> Result<bool, Error> {
        let Some(switch) = &mut self.switching else {
            return Ok(false);
        };
        if switch.closed() {
            return Ok(true);
        }
        if method == "session.closed" && switch.deferred.is_some() {
            switch
                .held
                .output
                .push_back(Output::Notice(method.into(), params.clone()));
            return Ok(true);
        }
        if matches!(method, "approval.resolved" | "approval.cancelled") {
            switch.held.settle(params)?;
        }
        if method == "approval.request" && switch.reconnecting() {
            return switch.held.push(method, params);
        }
        if !matches!(
            method,
            "session.event" | "session.display" | "session.model.progress"
        ) {
            return Ok(false);
        }
        let event = notice_event(method, params);
        if default_changed(method, params) {
            if !switch.reconnecting() {
                return Ok(false);
            }
            let notice = decode_event(method, params)?;
            if notice.event.sequence > self.default_through
                && let EventContent::BranchDefault(change) = notice.event.content
            {
                self.observe_default(&change.branch);
                self.select_branch(&change.branch, notice.event.sequence);
            }
        } else if matches!(event["type"].as_str(), Some("turn" | "context" | "display"))
            || event["type"] == "input" && event["name"] == "consumed"
        {
            let notice = decode_event(method, params)?;
            self.observe_progress(&notice);
            if matches!(
                notice.event.content,
                EventContent::InputConsumed(_) | EventContent::TurnEnd(_)
            ) {
                self.observe_submission(&notice.branch_id, &notice.event);
            }
        }
        let switch = self.switching.as_mut().unwrap();
        if !switch.reconnecting()
            && matches!(
                (event["type"].as_str(), event["name"].as_str()),
                (Some("context"), Some("configured")) | (Some("permission"), Some("changed"))
            )
        {
            switch.stale = true;
            return Ok(true);
        }
        if !switch.held.push(method, params)? {
            let live = std::mem::take(&mut switch.held.live);
            for item in std::mem::take(&mut switch.held).output {
                match item {
                    Output::Notice(method, params) if method == "approval.request" => {
                        switch.held.push(&method, &params)?;
                    }
                    Output::MemberApproval(ready) => {
                        switch.held.output.push_back(Output::MemberApproval(ready));
                    }
                    _ => {}
                }
            }
            switch.held.live = live;
            switch.stale = true;
            self.recheck();
        }
        Ok(true)
    }
}

pub(crate) struct Ready {
    state: ResumeState,
    attached: Attached,
    goal: Option<dim_agent_types::GoalRead>,
}

enum ResumeState {
    Live(Option<(Box<Config>, u64)>, prompts::tools::Interrupted),
    Snapshot(Snapshot),
}

pub(crate) struct Snapshot {
    cold_readers: HashMap<String, Box<children::Reader>>,
    states: Vec<(u64, Update)>,
    session: Box<Session>,
    updates: Vec<Update>,
    questions: Vec<PendingQuestions>,
    replayed_children: HashMap<String, Option<String>>,
    checked_subagent_branches: HashMap<String, u64>,
    default: Option<String>,
}

pub(super) fn notice_event<'a>(method: &str, params: &'a Value) -> &'a Value {
    match method {
        "session.event" => &params["event"],
        "session.display" => &params["item"],
        _ => &Value::Null,
    }
}

pub(super) fn decode_event(method: &str, params: &Value) -> Result<EventNotice, Error> {
    if method == "session.event" {
        decode_native(params.clone())
    } else {
        Ok(decode_native::<DisplayNotice>(params.clone())?.into())
    }
}

fn matches_current_state(last: &v2::StateUpdate, current: &v2::StateUpdate) -> bool {
    match (last, current) {
        (v2::StateUpdate::Idle(a), v2::StateUpdate::Idle(b)) => {
            a.background == b.background
                && (b.stop_reason.is_none() || a.stop_reason == b.stop_reason)
        }
        _ => last == current,
    }
}

pub(super) fn default_changed(method: &str, params: &Value) -> bool {
    let event = notice_event(method, params);
    params["branchId"] == ROOT_BRANCH_ID && event["type"] == "branch" && event["name"] == "default"
}

impl Session {
    fn adopt_outcomes(&mut self, session: &mut Session, replay: bool) {
        self.v2
            .tools
            .recover(std::mem::take(&mut session.v2.interrupted));
        if !replay {
            self.v2.tools.adopt(
                &session.projection.branch,
                std::mem::take(&mut session.v2.tools),
            );
        }
        for (id, update) in std::mem::take(&mut session.v2.compactions) {
            if self
                .v2
                .compactions
                .get(&id)
                .is_none_or(|old| old.status.value() == Some(&v2::CompactionStatus::InProgress))
            {
                self.v2.compactions.insert(id, update);
            }
        }
    }

    fn adopt(&mut self, mut session: Session, questions: Vec<PendingQuestions>) {
        if self.projection.branch != session.projection.branch {
            self.v2.after_fork_configuring = false;
            self.goal.dirty = 0;
        }
        if self.projection.branch != session.projection.branch
            || self.received_through() < session.projection.through
        {
            self.v2
                .discard_compaction_stop(&self.projection.branch, |id| id.is_none());
        }
        self.v2.observe_default(&session.projection.branch);
        self.v2.reconcile(&session.v2);
        if self.has_command_v2() && self.projection.branch == session.projection.branch {
            session.v2.activity.deferred = Self::merge_reason(
                self.v2.activity.deferred.take(),
                session.v2.activity.deferred,
            );
        }
        self.v2.activity = session.v2.activity;
        self.v2.adopt_progress(&session.projection);
        self.v2.reset_turn();
        self.usage_pending = None;
        self.usage_again = false;
        self.v2.default_through = self.v2.default_through.max(session.v2.default_through);
        self.projection = session.projection;
        self.config = session.config;
        self.model_through = session.model_through;
        self.merge_questions(questions);
    }

    pub(super) fn merge_questions(&mut self, pages: Vec<PendingQuestions>) {
        for page in pages {
            let branch = page.branch_id;
            for batch in page.batches {
                let calls: Vec<_> = batch.calls.iter().map(ToolCallView::from).collect();
                self.questions
                    .asked(&branch, &batch.event_id, &batch.request_id, &calls);
            }
            self.question_through.insert(branch, page.through);
        }
    }
}

pub(super) fn history_too_large(error: &Error) -> bool {
    error
        .data
        .as_ref()
        .is_some_and(|d| d["nativeAppError"] == "history_too_large")
}

pub(super) async fn step<T>(future: impl Future<Output = Result<T, Error>>) -> Result<T, Error> {
    tokio::time::timeout(Duration::from_secs(30), future)
        .await
        .map_err(|_| Error::new(-32001, "Session resume timed out"))?
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Read<'a> {
    #[serde(skip)]
    time_each_page: bool,
    session_id: &'a str,
    branch_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) through: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    after: Option<Value>,
}

impl<'a> Read<'a> {
    pub(super) fn new(session_id: &'a str, branch_id: &'a str) -> Self {
        Self {
            time_each_page: true,
            session_id,
            branch_id,
            through: None,
            after: None,
        }
    }

    pub(super) fn opening(session_id: &'a str, branch_id: &'a str, through: Option<u64>) -> Self {
        Self {
            time_each_page: false,
            through,
            ..Self::new(session_id, branch_id)
        }
    }

    async fn page<T: serde::de::DeserializeOwned>(
        &self,
        rpc: &Rpc,
        method: &'static str,
    ) -> Result<T, Error> {
        let read = rpc.typed(method, encode_native(self)?);
        if self.time_each_page {
            step(read).await
        } else {
            read.await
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
            let page: PendingTasks = self.page(rpc, "session.exec.pending").await?;
            tasks.extend(page.tasks);
            if !self.advance(page.branch_id, page.through, page.next)? {
                return Ok(tasks);
            }
        }
    }

    pub(super) async fn questions(
        &mut self,
        rpc: &Rpc,
        pages: &mut Vec<PendingQuestions>,
    ) -> Result<(), Error> {
        loop {
            let mut page: PendingQuestions = self.page(rpc, "session.question.pending").await?;
            let more = self.advance(page.branch_id.clone(), page.through, page.next.take())?;
            pages.push(page);
            if !more {
                return Ok(());
            }
        }
    }

    pub(super) async fn delegations(
        &mut self,
        rpc: &Rpc,
    ) -> Result<Vec<dim_agent_types::PendingDelegation>, Error> {
        let mut requests = Vec::new();
        loop {
            let page: PendingDelegations = self.page(rpc, "session.collaboration.pending").await?;
            requests.extend(page.requests);
            if !self.advance(page.branch_id, page.through, page.next)? {
                return Ok(requests);
            }
        }
    }

    async fn pending(
        &mut self,
        rpc: &Rpc,
        s: &mut Session,
        replaying: bool,
    ) -> Result<(Vec<Update>, Vec<PendingQuestions>), Error> {
        let tasks = if s.config.methods.contains("session.exec.pending") {
            Some(self.tasks(rpc).await?)
        } else {
            None
        };
        let mut inputs = Vec::new();
        let mut questions = Vec::new();
        if s.config.methods.contains("session.input.pending") {
            loop {
                let page: PendingInputs =
                    step(rpc.typed("session.input.pending", encode_native(&*self)?)).await?;
                inputs.extend(page.inputs);
                if !self.advance(page.branch_id, page.through, page.next)? {
                    break;
                }
            }
            if let Some(through) = self.through {
                let ids = inputs.iter().map(|input| input.input_id.as_str()).collect();
                s.v2.snapshot_pending(self.branch_id, through, &ids);
            }
        }
        if s.config.methods.contains("session.question.pending") {
            self.questions(rpc, &mut questions).await?;
        }
        if s.config.methods.contains("session.collaboration.pending") {
            let delegations = self.delegations(rpc).await?;
            s.v2.subagents
                .sync_pending(self.session_id, self.branch_id, &delegations);
        }
        let updates = if let Some(tasks) = tasks {
            if !replaying && s.config.methods.contains("session.tool.get") {
                #[derive(Serialize)]
                #[serde(rename_all = "camelCase")]
                struct Lookup<'a> {
                    #[serde(flatten)]
                    read: &'a Read<'a>,
                    request_id: &'a str,
                    call_id: &'a str,
                }
                for task in &tasks {
                    if s.v2.tools.has_input(self.branch_id, task) {
                        continue;
                    }
                    let params = encode_native(Lookup {
                        read: self,
                        request_id: &task.request_id,
                        call_id: &task.call_id,
                    })?;
                    if let Ok(result) =
                        step(rpc.typed::<dim_agent_types::ToolRead>("session.tool.get", params))
                            .await
                        && let Some(call) = result.call
                        && result.branch_id == self.branch_id
                        && Some(result.through) == self.through
                        && call.request_id == task.request_id
                        && call.call.id == task.call_id
                    {
                        s.v2.tools.event(
                            self.branch_id,
                            &s.cwd,
                            &EventContent::ToolUse(call),
                            0,
                            prompts::tools::View::Current,
                            &mut Vec::new(),
                            s.turn_ids,
                        );
                    }
                }
            }
            s.v2.tools.sync(
                &s.projection.branch,
                &tasks,
                s.projection.through,
                s.turn_ids,
            )
        } else {
            Vec::new()
        };
        for input in inputs {
            s.projection.pending_input(input);
        }
        Ok((updates, questions))
    }

    async fn current(&mut self, rpc: &Rpc, s: &mut Session) -> Result<u64, Error> {
        let state: TurnRead = step(rpc.typed("session.turn.get", encode_native(&*self)?)).await?;
        if state.branch_id != self.branch_id {
            return Err(Error::internal_error());
        }
        self.through = Some(state.through);
        s.projection.through = state.through;
        if let Some(turn) = &state.turn {
            s.v2.observe_through(state.branch_id, turn.sequence);
        }
        let after = state.turn.as_ref().map_or(0, |turn| turn.sequence);
        let (id, branch) = (self.session_id, self.branch_id);
        let mut reading_previous = state.turn.as_ref().is_some_and(|turn| turn.ended);
        s.projection.turn = state
            .turn
            .filter(|turn| !turn.ended)
            .map(|turn| turn.turn_id);
        let from = loop {
            s.v2.tools.begin_snapshot();
            let result = async {
                let from = if reading_previous {
                    #[derive(Deserialize)]
                    #[serde(rename_all = "camelCase")]
                    struct LatestTurn {
                        turn_start: u64,
                    }
                    let args = DisplayMode::Legacy.page_params(id, branch, None, self.through, 1);
                    let latest: LatestTurn = step(rpc.typed("session.history", args)).await?;
                    latest.turn_start
                } else {
                    after
                };
                scan(rpc, id, branch, from, state.through, |event| {
                    s.v2.observe_stop_events(branch, std::slice::from_ref(&event));
                    reading_previous &= event.sequence < after;
                    let current = event.sequence > after;
                    s.v2.observe_submission(branch, &event);
                    let relevant = match &event.content {
                        EventContent::Compact
                        | EventContent::Compaction(_)
                        | EventContent::CompactionSummary(_) => true,
                        EventContent::CompactionStart(start) => {
                            current || start.trigger == dim_agent_types::CompactionTrigger::Manual
                        }
                        EventContent::Input(_)
                        | EventContent::InputApplied(_)
                        | EventContent::InputDeleted(_)
                        | EventContent::InputConsumed(_) => current && s.projection.turn.is_some(),
                        EventContent::StopInterrupt
                        | EventContent::ToolCall(_)
                        | EventContent::ToolCompleted(_)
                        | EventContent::ToolResult(_)
                        | EventContent::ModelStart(_)
                        | EventContent::ModelEnd(_) => current,
                        _ => false,
                    };
                    if relevant {
                        let _ = s.project_v2(&event, &mut Vec::new());
                    } else {
                        s.v2.tools.event(
                            branch,
                            &s.cwd,
                            &event.content,
                            event.sequence,
                            prompts::tools::View::Current,
                            &mut Vec::new(),
                            s.turn_ids,
                        );
                    }
                    false
                })
                .await
                .map(|()| from)
            }
            .await;
            let error = match result {
                Ok(from) => break from,
                Err(error) => error,
            };
            if !reading_previous || !history_too_large(&error) {
                return Err(error);
            }
            s.v2.activity = Default::default();
            s.v2.tools = Default::default();
            reading_previous = false;
        };
        s.v2.retire_consumed(branch, after);
        if let Some(active) = state.output {
            s.projection.active_output(&active);
        }
        Ok(from)
    }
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

async fn catch_up(
    rpc: &Rpc,
    id: &str,
    branch: &str,
    after: u64,
    through: Option<u64>,
) -> Result<(VecDeque<Event>, u64, Option<u64>), Error> {
    let mut start = after;
    let mut distance = 1u64;
    let (mut page, mut next) = loop {
        match forward(rpc, id, branch, start, through).await {
            Err(e) if start > 0 && e.code == agent_client_protocol::ErrorCode::INVALID_PARAMS => {
                start = start.saturating_sub(distance);
                distance = distance.saturating_mul(2);
            }
            Ok((page, _)) if page.through < after => return Err(Error::internal_error()),
            result => break result?,
        }
    };
    while let Some(cursor) = next.filter(|&cursor| cursor <= after) {
        (page, next) = forward(rpc, id, branch, cursor, Some(page.through)).await?;
    }
    let mut events = page
        .events
        .into_iter()
        .map(decode_native)
        .collect::<Result<VecDeque<Event>, _>>()?;
    events.retain(|event| event.sequence > after);
    Ok((events, page.through, next))
}

pub(super) async fn scan(
    rpc: &Rpc,
    id: &str,
    branch: &str,
    mut after: u64,
    through: u64,
    mut visit: impl FnMut(Event) -> bool,
) -> Result<(), Error> {
    while after < through {
        let (events, _, next) = step(catch_up(rpc, id, branch, after, Some(through))).await?;
        for event in events {
            if visit(event) {
                return Ok(());
            }
        }
        let Some(cursor) = next else { break };
        after = cursor;
    }
    Ok(())
}

pub(super) async fn directory(rpc: &Rpc, id: &str) -> Result<BranchDirectory, Error> {
    step(rpc.typed(
        "session.branches",
        encode_native(SessionId { session_id: id })?,
    ))
    .await
}

fn default_through(tree: &BranchDirectory) -> u64 {
    tree.branches
        .iter()
        .find(|b| b.branch_id == ROOT_BRANCH_ID)
        .map_or(0, |b| b.head)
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

async fn configure(
    rpc: &Rpc,
    id: &str,
    branch: &str,
    attached: &Attached,
    options: Vec<v2::InitialSessionConfigOption>,
) -> Result<Config, Error> {
    let mut config = branch_config(rpc, id, branch, Some(attached)).await?;
    for option in options {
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
    Ok(config)
}

async fn refresh_config(
    rpc: &Rpc,
    id: &str,
    branch: &str,
    config: &mut Config,
    through: Option<u64>,
) -> Result<u64, Error> {
    let cut = if rpc.supports("session.model.get") {
        let (cut, model) = step(crate::config::adopted(rpc, id, branch, through)).await?;
        if through.is_some_and(|fixed| fixed != cut) {
            return Err(Error::internal_error());
        }
        if model.is_some() {
            config.model = model;
        }
        cut
    } else if let Some(cut) = through {
        cut
    } else {
        let tree = directory(rpc, id).await?;
        if tree
            .default_branch_id
            .as_deref()
            .is_some_and(|current| current != branch)
        {
            return Err(busy());
        }
        tree.branches
            .into_iter()
            .find(|b| b.branch_id == branch)
            .ok_or_else(Error::internal_error)?
            .head
    };
    if config.preset.is_some() {
        config.preset = Some(
            step(crate::config::permission(rpc, id, branch))
                .await?
                .policy
                .preset,
        );
    }
    Ok(cut)
}

pub(super) async fn read_live(
    rpc: &Rpc,
    session_id: &str,
    branch_id: &str,
) -> Result<dim_agent_types::ToolLiveSnapshot, Error> {
    let snapshot: dim_agent_types::ToolLiveSnapshot = step(rpc.typed(
        dim_agent_types::TOOL_LIVE_FEATURE,
        encode_native(Target {
            session_id,
            branch_id,
        })?,
    ))
    .await?;
    if snapshot.branch_id != branch_id {
        return Err(Error::internal_error());
    }
    Ok(snapshot)
}

pub(super) async fn read_open_live(
    rpc: &Rpc,
    session_id: &str,
    branch: Option<&str>,
    tree: Option<&BranchDirectory>,
    other_branches: bool,
    reads: &LiveReads,
) -> Result<(), Error> {
    let others = tree
        .filter(|_| other_branches)
        .into_iter()
        .flat_map(|tree| tree.branches.iter())
        .filter(|item| Some(item.branch_id.as_str()) != branch && item.state != "ended")
        .map(|item| item.branch_id.as_str());
    for branch_id in branch.into_iter().chain(others) {
        let snapshot = read_live(rpc, session_id, branch_id).await?;
        let (ack, received) = tokio::sync::oneshot::channel();
        let work = Work::LiveRead(session_id.into(), reads.token, snapshot, ack);
        reads
            .incoming
            .send(Incoming::Work(reads.generation, Box::new(work)))
            .await
            .map_err(|_| rpc::unavailable())?;
        received.await.map_err(|_| rpc::unavailable())?;
    }
    Ok(())
}

#[derive(Clone)]
struct ActiveResume {
    branch: String,
    through: u64,
    goal: bool,
    tool_live: bool,
    questions: bool,
}

#[expect(
    clippy::too_many_arguments,
    reason = "explicit resume preparation inputs"
)]
async fn prepare(
    rpc: &Rpc,
    id: &str,
    args: v2::ResumeSessionRequest,
    replay: Option<Publisher>,
    prompt: Option<String>,
    children: children::Resume,
    staged: &crate::mcp::Bindings,
    active: Option<ActiveResume>,
    mut receipts: prompts::State,
    goals: bool,
    turn_ids: bool,
    reads: &LiveReads,
) -> Result<Box<Ready>, Error> {
    check_roots(&args.additional_directories).await?;
    let cwd = canonical(&args.cwd.into_inner()).await?;
    let roots = v2_roots(args.additional_directories);
    let (attached, recovered) = match step(attach_session(rpc, id, Some(cwd.clone()), None)).await {
        Ok(attached) => (attached, false),
        Err(error)
            if prompt.is_none()
                && error.data.as_ref().is_some_and(|data| {
                    matches!(
                        data["nativeAppError"].as_str(),
                        Some("provider_route_unavailable" | "provider_route_disabled")
                    )
                })
                && rpc.supports("session.model.update.requireExpiredRoute")
                && rpc.supports("session.model.get") =>
        {
            let Some(model) = args
                .config_options
                .iter()
                .find(|option| option.config_id.0.as_ref() == "model")
                .and_then(|option| option.value.as_id())
            else {
                return Err(error);
            };
            step(set_roots(rpc, id, &roots)).await?;
            if step(Config::recover_model(rpc, id, Some(&cwd), &model.0, true))
                .await
                .is_err()
            {
                return Err(error);
            }
            let attached = step(attach_session(rpc, id, Some(cwd.clone()), None))
                .await
                .map_err(|_| error)?;
            (attached, true)
        }
        Err(error) => return Err(error),
    };
    let change = step(system_prompt::Change::prepare(
        rpc,
        id,
        &attached,
        prompt,
        reads.generation,
    ))
    .await?;
    let tree = directory(rpc, id).await?;
    let branch = default_branch(Some(&tree), &attached);
    if !recovered {
        step(set_roots(rpc, id, &roots)).await?;
    }
    let active_match = active.filter(|entry| entry.branch == branch);
    let delivered = active_match.as_ref().map(|entry| entry.through);
    let active_goal = active_match.as_ref().is_some_and(|entry| entry.goal);
    let active_tool_live = active_match.as_ref().is_some_and(|entry| entry.tool_live);
    let active_questions = active_match.as_ref().is_some_and(|entry| entry.questions);
    let live = replay.is_none() && delivered.is_some();
    if live {
        let delivered = delivered.unwrap_or(0);
        let through = dim_client::wire::resume_cursor(
            attached.default_branch.as_ref(),
            attached.sequence,
            branch,
        )
        .filter(|&through| through >= delivered)
        .or_else(|| {
            tree.branches
                .iter()
                .find(|b| b.branch_id == branch)
                .map(|b| b.head)
        });
        receipts
            .interrupted
            .lookup(rpc, id, branch, delivered, through, turn_ids)
            .await?;
    }
    let configuring = !args.config_options.is_empty();
    if live && !configuring && change.is_none() {
        if active_tool_live {
            read_open_live(rpc, id, Some(branch), Some(&tree), active_questions, reads).await?;
        }
        let goal = if goals && active_goal {
            super::read_goal_optional(rpc, id, branch, delivered.unwrap_or(0)).await
        } else {
            None
        };
        return Ok(Box::new(Ready {
            state: ResumeState::Live(None, receipts.interrupted),
            attached,
            goal,
        }));
    }
    let mut config = configure(rpc, id, branch, &attached, args.config_options).await?;
    if let Some(change) = change {
        change.apply(rpc, None).await?;
    }
    if live {
        let cut = refresh_config(rpc, id, branch, &mut config, None).await?;
        if config.methods.contains(dim_agent_types::TOOL_LIVE_FEATURE) {
            read_open_live(
                rpc,
                id,
                Some(branch),
                Some(&tree),
                config.methods.contains("session.question.pending"),
                reads,
            )
            .await?;
        }
        let goal = if goals && config.methods.contains("session.goal.get") {
            super::read_goal_optional(rpc, id, branch, cut.max(delivered.unwrap_or(0))).await
        } else {
            None
        };
        return Ok(Box::new(Ready {
            state: ResumeState::Live(Some((Box::new(config), cut)), receipts.interrupted),
            attached,
            goal,
        }));
    }
    let replay = if let Some(replay) = replay {
        let updated;
        let tree = if configuring {
            updated = directory(rpc, id).await?;
            if default_branch(Some(&updated), &attached) != branch {
                return Err(busy());
            }
            &updated
        } else {
            &tree
        };
        let chain = Chain::new(Some(tree), branch);
        if !chain.reaches_root {
            return Err(Error::new(-32603, "Session ancestry is incomplete"));
        }
        let head = if branch != ROOT_BRANCH_ID {
            let head = tree
                .branches
                .iter()
                .find(|b| b.branch_id == branch)
                .ok_or_else(Error::internal_error)?
                .head;
            let (page, _) = step(forward(rpc, id, branch, head, None)).await?;
            receipts.replay_events(branch, page.events)?;
            Some(head)
        } else {
            None
        };
        Some(Replay {
            publisher: replay,
            chain,
            head,
            delivered,
        })
    } else {
        None
    };
    let (mut snapshot, goal) = snapshot(
        rpc,
        id,
        branch,
        cwd,
        config,
        (replay, Some(&tree), Some(children)),
        Some((goals, staged)),
        receipts,
        turn_ids,
        reads,
    )
    .await?;
    snapshot.session.grantable = attached.origin.as_deref().is_some_and(|o| o != "internal")
        && attached.parent_session_id.is_none();
    snapshot.session.agent_id = attached.agent_id.clone();
    Ok(Box::new(Ready {
        state: ResumeState::Snapshot(snapshot),
        attached,
        goal,
    }))
}

pub(super) fn replay_session(
    branch: &str,
    cwd: String,
    config: Config,
    turn_ids: bool,
    compaction_updates: bool,
) -> Session {
    Session {
        turn_ids,
        projection: Projection::new(branch, cwd.clone(), compaction_updates),
        cwd,
        config,
        ..Default::default()
    }
}

struct Replay {
    publisher: Publisher,
    chain: Chain,
    head: Option<u64>,
    delivered: Option<u64>,
}

async fn open_questions(
    rpc: &Rpc,
    session_id: &str,
    tree: Option<&BranchDirectory>,
    skip: Option<&str>,
    pages: &mut Vec<PendingQuestions>,
) -> Result<(), Error> {
    let Some(tree) = tree else { return Ok(()) };
    for branch in tree
        .branches
        .iter()
        .filter(|b| Some(b.branch_id.as_str()) != skip && b.state != "ended")
    {
        Read::new(session_id, &branch.branch_id)
            .questions(rpc, pages)
            .await?;
    }
    Ok(())
}

async fn open_delegations(
    rpc: &Rpc,
    session_id: &str,
    tree: Option<&BranchDirectory>,
    skip: &str,
    subagents: &mut prompts::subagents::Subagents,
    checked: &mut HashMap<String, u64>,
) -> Result<(), Error> {
    let Some(tree) = tree else { return Ok(()) };
    for branch in tree.branches.iter().filter(|b| b.branch_id != skip) {
        if branch.state == "ended" {
            checked.insert(branch.branch_id.clone(), branch.head);
            continue;
        }
        let mut read = Read::new(session_id, &branch.branch_id);
        let delegations = read.delegations(rpc).await?;
        subagents.sync_pending(session_id, &branch.branch_id, &delegations);
        checked.insert(branch.branch_id.clone(), read.through.unwrap());
    }
    Ok(())
}

#[expect(clippy::too_many_arguments, reason = "explicit snapshot inputs")]
async fn snapshot(
    rpc: &Rpc,
    id: &str,
    branch: &str,
    cwd: String,
    config: Config,
    (replay, tree, children): (
        Option<Replay>,
        Option<&BranchDirectory>,
        Option<children::Resume>,
    ),
    finish: Option<(bool, &crate::mcp::Bindings)>,
    v2: prompts::State,
    turn_ids: bool,
    reads: &LiveReads,
) -> Result<(Snapshot, Option<GoalRead>), Error> {
    let mut session = Box::new(Session {
        followers: children::enabled(rpc).then(HashMap::new),
        v2,
        ..replay_session(branch, cwd, config, turn_ids, false)
    });
    let mut read = Read::new(id, branch);
    let replaying = replay.is_some();
    let (states, replay_output, from) = if let Some(replay) = replay {
        let (states, publisher, order) = replay.history(rpc, id, &mut session, None).await?;
        read.through = Some(session.projection.through);
        (states, Some((publisher, order)), 0)
    } else {
        let from = read.current(rpc, &mut session).await?;
        (Vec::new(), None, from)
    };
    session
        .v2
        .interrupted
        .lookup(rpc, id, branch, from, read.through, turn_ids)
        .await?;
    let cut = refresh_config(rpc, id, branch, &mut session.config, read.through).await?;
    session.v2.activity.config_through = cut;
    session.model_through = cut;
    let (mut updates, mut questions) = read.pending(rpc, &mut session, replaying).await?;
    if !replaying {
        updates.clear();
    }
    let mut replayed_children = if replaying {
        session.v2.subagents.replayed_titles()
    } else {
        HashMap::new()
    };
    let mut checked_subagent_branches = HashMap::new();
    if session.config.methods.contains("session.question.pending") {
        open_questions(rpc, id, tree, Some(branch), &mut questions).await?;
    }
    if session
        .config
        .methods
        .contains(dim_agent_types::TOOL_LIVE_FEATURE)
    {
        read_open_live(
            rpc,
            id,
            Some(branch),
            tree,
            session.config.methods.contains("session.question.pending"),
            reads,
        )
        .await?;
    }
    let reads_delegations = session
        .config
        .methods
        .contains("session.collaboration.pending");
    if replaying || reads_delegations {
        checked_subagent_branches.insert(branch.to_owned(), session.projection.through);
    }
    if reads_delegations {
        open_delegations(
            rpc,
            id,
            tree,
            branch,
            &mut session.v2.subagents,
            &mut checked_subagent_branches,
        )
        .await?;
    }
    let children = children.filter(|_| session.followers.is_some());
    let replay_members = replaying
        && children.as_ref().is_some_and(|children| {
            !children.previous.is_empty() || session.v2.subagents.member_ids().next().is_some()
        });
    let verify = async {
        let directory = directory(rpc, id).await?;
        if let Some((_, staged)) = finish {
            if directory
                .default_branch_id
                .as_deref()
                .is_some_and(|b| b != branch)
            {
                return Err(busy());
            }
            if replay_members {
                step(staged.ensure(id)).await?;
            }
        }
        Ok(directory)
    };
    let mut cold_readers = HashMap::new();
    let verified = match (children, replay_output) {
        (Some(children), Some((publisher, order))) => {
            session.v2.subagents.include_previous(id, children.previous);
            let (verified, ()) = tokio::try_join!(
                biased;
                verify,
                publisher.replay_children(
                    rpc, id, &mut session, order, &mut replayed_children, children.stop,
                ),
            )?;
            verified
        }
        (children, _) => {
            if let Some(children) = children {
                cold_readers = children.cold(rpc, id, &session).await;
            }
            verify.await?
        }
    };
    for branch in &verified.branches {
        if branch.state == "ended" {
            session.v2.end_branch(&branch.branch_id);
        }
    }
    session.v2.default_through = default_through(&verified);
    let mut goal = None;
    if let Some((goals, staged)) = finish {
        if goals && session.config.methods.contains("session.goal.get") {
            goal = super::read_goal_optional(rpc, id, branch, session.projection.through).await;
        }
        if !replay_members {
            step(staged.ensure(id)).await?;
        }
    }
    let snapshot = Snapshot {
        cold_readers,
        states,
        session,
        updates,
        questions,
        replayed_children,
        checked_subagent_branches,
        default: verified.default_branch_id,
    };
    Ok((snapshot, goal))
}

#[derive(Clone)]
struct OutputPosition {
    branch: String,
    request: String,
    thought: bool,
    characters: u64,
}

#[derive(Clone)]
enum Source {
    Child(Signal),
    Replay(u64),
    Static(crate::outbox::Stream, Arc<std::sync::Mutex<Shown>>),
    Image(CancellationToken),
}

pub(crate) struct Frame {
    source: Source,
    position: Option<OutputPosition>,
    data: Encoded,
    ack: tokio::sync::oneshot::Sender<Result<Option<Encoded>, Error>>,
}

struct Encoded {
    handoff: Option<Box<children::Reader>>,
    notification: Box<v2::UpdateSessionNotification>,
    size: usize,
    child: bool,
    open: Option<(Box<prompts::tools::Record>, bool)>,
    fact: Option<u64>,
}

pub(super) fn oversized_update() -> Error {
    Error::new(-32001, "Session update exceeds the output frame limit")
}

fn update_bytes(value: &impl Serialize) -> Result<usize, Error> {
    Ok(size(value)? + UPDATE_OVERHEAD_BYTES)
}

pub(super) fn update_size(value: &impl Serialize) -> Result<usize, Error> {
    let size = update_bytes(value)?;
    if size > crate::FRAME_LIMIT {
        return Err(oversized_update());
    }
    Ok(size)
}

impl Outbox {
    fn encode_update(&self, id: &str, update: Update) -> Result<Encoded, Error> {
        Encoded::build(id, self.child_roots(update), false)
    }

    fn encode_child(&self, id: &str, update: Update) -> Result<Encoded, Error> {
        Encoded::build(id, self.child_roots(update), true)
    }

    fn child_roots(&self, mut update: Update) -> Update {
        if let Update::SubagentUpdate(sub) = &mut update
            && self.additional_directories
        {
            sub.additional_directories = MaybeUndefined::Value(Vec::new());
        }
        update
    }
}

impl Encoded {
    fn open(id: &str, record: prompts::tools::Record, ancestor: bool) -> Result<Self, Error> {
        let mut data = Self::build(id, Update::ToolCallUpdate(record.call.clone()), false)?;
        data.open = Some((Box::new(record), ancestor));
        Ok(data)
    }

    fn build(id: &str, update: Update, child: bool) -> Result<Self, Error> {
        let notification = Box::new(v2::UpdateSessionNotification::new(id, update));
        let size = if child {
            update_bytes(&notification)?
        } else {
            update_size(&notification)?
        };
        Ok(Self {
            handoff: None,
            notification,
            size,
            child,
            open: None,
            fact: None,
        })
    }

    fn publish(
        mut self,
        cx: &ConnectionTo<Client>,
        outbox: &Outbox,
        mut session: Option<&mut Session>,
        replayed: Option<&mut Shown>,
    ) -> Result<(), Error> {
        let id = &self.notification.session_id.0;
        if let Some((open, ancestor)) = &mut self.open {
            let call = if let Some(s) = &mut session {
                s.v2.tools.historical(open, *ancestor, s.turn_ids)
            } else {
                open.call.clone().status(v2::ToolCallStatus::Completed)
            };
            if session.is_some() || *ancestor {
                self.notification.update = Update::ToolCallUpdate(call);
            }
        }
        if !self.child
            && replayed.is_none()
            && let Some(s) = &mut session
        {
            if let Update::ToolCallUpdate(call) = &mut self.notification.update
                && s.images.reads.contains_key(call.tool_call_id.0.as_ref())
                && s.v2
                    .delivery
                    .shown
                    .tools
                    .contains_key(call.tool_call_id.0.as_ref())
                && !s.prepare_card(cx, outbox, id, call)?
            {
                return Ok(());
            }
            if let Update::StateUpdate(state) = &self.notification.update
                && let Some(list) = state.background()
            {
                for record in s.v2.tools.missing_background(&s.v2.delivery.shown, list) {
                    Self::open(id, record, false)?.publish(cx, outbox, Some(s), None)?;
                }
            }
        }
        outbox.notify(cx, "session/update", encode_native(&self.notification)?)?;
        if self.child {
            return Ok(());
        }
        let seq = self.open.as_ref().map_or(0, |(r, _)| r.sequence);
        if let Some(s) = &mut session {
            match &self.notification.update {
                Update::ToolCallUpdate(call)
                    if self.open.as_ref().is_none_or(|(r, _)| {
                        !prompts::tools::terminal(call) || prompts::tools::terminal(&r.call)
                    }) =>
                {
                    if prompts::tools::terminal(call) {
                        s.finish_image(cx, outbox, id, &call.tool_call_id.0)?;
                    }
                    s.v2.tools.observe(call, self.open.map(|(r, _)| *r));
                }
                Update::UserMessage(m) if m.content.is_value() => {
                    s.images.reads.remove(m.message_id.0.as_ref());
                }
                _ => {}
            }
        }
        if let Some(shown) = replayed.or_else(|| session.map(|s| &mut s.v2.delivery.shown)) {
            match self.notification.update {
                Update::UserMessage(m) if m.content.is_value() => {
                    shown.messages.insert(m.message_id.to_string());
                }
                Update::CompactionUpdate(c) => {
                    if let Some(status) = c.status.value() {
                        shown
                            .compactions
                            .insert(c.compaction_id.to_string(), status.clone());
                    }
                }
                Update::StateUpdate(state) if state.background().is_some() => {
                    shown.last = Some(state)
                }
                Update::ToolCallUpdate(call) => {
                    let id = call.tool_call_id.to_string();
                    if prompts::tools::terminal(&call) {
                        shown.tools.remove(&id);
                    } else {
                        let entry = shown.tools.entry(id).or_default().get_or_insert_with(|| {
                            (seq, v2::ToolCallUpdate::new(call.tool_call_id.clone()))
                        });
                        entry.1.apply_update(call);
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Images {
    pub(super) connection: CancellationToken,
    pub(super) waiting: HashSet<String>,
    reads: HashMap<String, (prompts::ImageRead, tokio_util::sync::DropGuard)>,
    serial: Arc<tokio::sync::Mutex<()>>,
}

impl Images {
    pub(super) fn wait_for_turn(&mut self, turn: &str) {
        for (key, (read, _)) in &self.reads {
            if matches!(read, prompts::ImageRead::Tool { foreground: Some(t), .. } if t == turn) {
                self.waiting.insert(key.clone());
            }
        }
    }

    pub(super) fn leave_branch(&mut self) {
        self.reads.retain(|_, (read, _)| match read {
            prompts::ImageRead::User(_) => false,
            prompts::ImageRead::Tool { foreground, .. } => {
                *foreground = None;
                true
            }
        });
    }
}

fn replacement(
    request: &str,
    thought: bool,
    content: Vec<v2::ContentBlock>,
    turn: Option<&str>,
) -> Update {
    let meta = turn.map(crate::lody::turn_meta_v2);
    let id = if thought {
        format!("thought:{request}")
    } else {
        request.to_owned()
    };
    complete(id.into(), thought, content, meta)
}

fn complete(
    id: v2::MessageId,
    thought: bool,
    content: Vec<v2::ContentBlock>,
    meta: Option<acp::Meta>,
) -> Update {
    let meta = meta.map_or(MaybeUndefined::Undefined, MaybeUndefined::Value);
    if thought {
        Update::AgentThought(v2::AgentThought::new(id).content(content).meta(meta))
    } else {
        Update::AgentMessage(v2::AgentMessage::new(id).content(content).meta(meta))
    }
}

enum ReplayItem {
    Text {
        request: String,
        thought: bool,
        turn: Option<String>,
        text: String,
    },
    Update(Box<Update>, usize),
    Image(String, Box<prompts::ImageRead>, usize),
}

#[derive(Default)]
struct ReplayQueue {
    items: std::collections::VecDeque<ReplayItem>,
    bytes: usize,
}

impl ReplayQueue {
    fn reserve(&mut self, size: usize) -> Result<(), Error> {
        self.bytes += size;
        if self.bytes > crate::FRAME_LIMIT {
            return Err(Error::new(
                -32001,
                "Replayed messages exceed the output frame limit",
            ));
        }
        Ok(())
    }

    fn append(
        &mut self,
        request: &str,
        thought: bool,
        turn: Option<&str>,
        part: String,
    ) -> Result<(), Error> {
        if part.is_empty() {
            return Ok(());
        }
        self.reserve(part.len())?;
        for item in &mut self.items {
            if let ReplayItem::Text {
                request: id,
                thought: kind,
                text,
                ..
            } = item
                && id == request
                && *kind == thought
            {
                text.push_str(&part);
                return Ok(());
            }
        }
        self.reserve(request.len())?;
        self.items.push_back(ReplayItem::Text {
            request: request.into(),
            thought,
            turn: turn.map(str::to_owned),
            text: part,
        });
        Ok(())
    }

    fn defer(&mut self, update: Update) -> Result<(), Error> {
        let size = size(&update)?;
        self.reserve(size)?;
        self.items
            .push_back(ReplayItem::Update(Box::new(update), size));
        Ok(())
    }
}

pub(super) struct Publisher {
    outbox: Outbox,
    incoming: mpsc::Sender<Incoming>,
    generation: u64,
    source: Source,
}

impl Publisher {
    async fn emit(
        &self,
        id: &str,
        update: Update,
        position: Option<OutputPosition>,
    ) -> Result<(), Error> {
        self.send(id, self.outbox.encode_update(id, update)?, position)
            .await
    }

    async fn send(
        &self,
        id: &str,
        data: Encoded,
        position: Option<OutputPosition>,
    ) -> Result<(), Error> {
        self.enqueue(data.size, data, |data, ack| {
            let frame = Frame {
                source: self.source.clone(),
                position: position.clone(),
                data,
                ack,
            };
            Work::Frame(id.into(), frame)
        })
        .await
    }

    pub(super) async fn enqueue<T>(
        &self,
        size: usize,
        mut data: T,
        frame: impl Fn(T, tokio::sync::oneshot::Sender<Result<Option<T>, Error>>) -> Work,
    ) -> Result<(), Error> {
        loop {
            let (ack, received) = tokio::sync::oneshot::channel();
            let frame = frame(data, ack);
            let child = matches!(&frame, Work::Frame(_, f) if f.data.child);
            self.incoming
                .send(Incoming::Work(self.generation, Box::new(frame)))
                .await
                .map_err(|_| rpc::unavailable())?;
            let Some(retry) = received.await.map_err(|_| rpc::unavailable())?? else {
                return Ok(());
            };
            data = retry;
            match &self.source {
                Source::Child(_) => self.outbox.drained().await?,
                Source::Replay(_) if child => step(self.outbox.drained()).await?,
                Source::Replay(_) => self.outbox.parent_replay().wait_for_capacity(size).await?,
                Source::Static(..) => self.outbox.history().wait_for_capacity(size).await?,
                Source::Image(_) => {
                    self.outbox
                        .wait_until(|| self.outbox.image_fits(size))
                        .await?
                }
            }
        }
    }

    async fn flush(
        &self,
        id: &str,
        projection: &Projection,
        queue: &mut ReplayQueue,
        files: ReplayReader<'_>,
        at_cut: bool,
    ) -> Result<(), Error> {
        while let Some(item) = queue.items.front() {
            if !at_cut
                && let ReplayItem::Text { request, .. } = item
                && !projection.output_closed(request)
            {
                break;
            }
            match queue.items.pop_front().unwrap() {
                ReplayItem::Image(input, read, size) => {
                    queue.bytes -= size;
                    let update = step(read.load(files, id, input)).await?;
                    self.emit(id, update, None).await?;
                }
                ReplayItem::Update(update, size) => {
                    queue.bytes -= size;
                    self.emit(id, *update, None).await?;
                }
                ReplayItem::Text {
                    request,
                    thought,
                    turn,
                    text,
                } => {
                    queue.bytes -= request.len() + text.len();
                    let position = OutputPosition {
                        branch: projection.branch.clone(),
                        request,
                        thought,
                        characters: text.chars().count() as u64,
                    };
                    let blocks = vec![v2::ContentBlock::Text(v2::TextContent::new(text))];
                    let update = replacement(&position.request, thought, blocks, turn.as_deref());
                    self.emit(id, update, Some(position)).await?;
                }
            }
        }
        Ok(())
    }

    pub(super) async fn replay_static(
        self,
        rpc: &Rpc,
        id: &str,
        first: static_history::First,
        turn_ids: bool,
    ) -> Result<(), Error> {
        let (chain, head, cwd, page) = first.parts()?;
        let mut session = Box::new(replay_session(
            &chain.branch,
            cwd,
            Config::default(),
            turn_ids,
            false,
        ));
        let replay = Replay {
            publisher: self,
            chain,
            head: Some(head),
            delivered: None,
        };
        replay.history(rpc, id, &mut session, Some(page)).await?;
        Ok(())
    }
}

impl Replay {
    async fn history(
        self,
        rpc: &Rpc,
        id: &str,
        s: &mut Session,
        mut first: Option<static_history::Page>,
    ) -> Result<(Vec<(u64, Update)>, Publisher, HashMap<String, usize>), Error> {
        let Self {
            publisher,
            chain,
            head,
            delivered,
        } = self;
        let mut states = Vec::new();
        let mut bytes = 0;
        let files = ReplayReader {
            rpc,
            static_read: match &publisher.source {
                Source::Static(stream, _) => Some((publisher.generation, stream)),
                _ => None,
            },
        };
        let standalone = files.static_read.is_some();
        let mut queue = ReplayQueue::default();
        let mut order = HashMap::new();
        for index in 0..=chain.current() {
            let branch = chain.branch(index);
            s.projection.enter_branch(branch);
            s.v2.tools.begin_replay();
            let mut after = 0;
            let mut through = chain.cut(index).or(head);
            loop {
                let (page, next) = if standalone {
                    static_history::page(files, id, branch, after, through.unwrap(), first.take())
                        .await?
                } else {
                    step(forward(rpc, id, branch, after, through)).await?
                };
                through = Some(page.through);
                for event in s.v2.replay_events(branch, page.events)? {
                    s.v2.observe_submission(branch, &event);
                    if index != chain.current()
                        && matches!(event.content, EventContent::InputApplied(_))
                    {
                        continue;
                    }
                    let fragment = match &event.content {
                        EventContent::Text(d) => {
                            Some((&d.request_id, &d.delta, false, d.turn_id.as_str()))
                        }
                        EventContent::Thinking(d) => {
                            Some((&d.request_id, &d.delta, true, d.turn_id.as_str()))
                        }
                        _ => None,
                    };
                    if let Some((request, delta, thought, turn)) = fragment {
                        let part = s.projection.committed_text(request, delta, thought);
                        queue.append(request, thought, s.turn_ids.then_some(turn), part)?;
                        continue;
                    }
                    step(s.hydrate_v2(files, id, &event)).await?;
                    let mut images = Vec::new();
                    let mut updates = s.project_v2(&event, &mut images);
                    s.v2.subagents
                        .replay_event(id, branch, &event, &mut updates);
                    for update in updates
                        .iter()
                        .filter(|u| {
                            matches!(u, Update::ToolCallUpdate(_))
                                || matches!(u, Update::CompactionUpdate(_))
                                    && matches!(
                                        event.content,
                                        EventContent::Compaction(_)
                                            | EventContent::CompactionSummary(_)
                                    )
                        })
                        .cloned()
                        .chain(
                            images
                                .iter()
                                .filter_map(|(_, read)| read.clone().interrupted()),
                        )
                    {
                        if let Update::ToolCallUpdate(call) = &update {
                            s.v2.tools.observe(call, None);
                        }
                        if standalone {
                            continue;
                        }
                        let mut data = publisher.outbox.encode_update(id, update)?;
                        data.fact = Some(event.sequence);
                        publisher.send(id, data, None).await?;
                    }
                    if !standalone {
                        for (input, read) in images.drain(..) {
                            updates.push(step(read.load(files, id, input)).await?);
                        }
                    }
                    for update in updates {
                        if let Update::SubagentUpdate(sub) = &update {
                            let index = order.len();
                            order.entry(sub.session_id.to_string()).or_insert(index);
                        }
                        if matches!(update, Update::StateUpdate(_)) {
                            if index == chain.current()
                                && delivered.is_some_and(|seq| event.sequence > seq)
                            {
                                bytes += size(&update)?;
                                if bytes > HELD_BYTES || states.len() >= 4096 {
                                    return Err(busy());
                                }
                                states.push((event.sequence, update));
                            }
                            continue;
                        }
                        if queue.items.is_empty() {
                            publisher.emit(id, update, None).await?;
                        } else {
                            queue.defer(update)?;
                        }
                    }
                    for (input, read) in images {
                        if queue.items.is_empty() {
                            let update = step(read.load(files, id, input)).await?;
                            publisher.emit(id, update, None).await?;
                        } else {
                            let bytes = input.len() + read.queued_bytes()?;
                            queue.reserve(bytes)?;
                            queue
                                .items
                                .push_back(ReplayItem::Image(input, Box::new(read), bytes));
                        }
                    }
                    if matches!(event.content, EventContent::ModelEnd(_)) {
                        publisher
                            .flush(id, &s.projection, &mut queue, files, false)
                            .await?;
                    }
                }
                let Some(cursor) = next else {
                    s.projection.through = page.through;
                    break;
                };
                after = cursor;
            }
            publisher
                .flush(id, &s.projection, &mut queue, files, true)
                .await?;
            let ancestor = index != chain.current();
            for record in s.v2.tools.finish_replay() {
                publisher
                    .send(id, Encoded::open(id, record, ancestor)?, None)
                    .await?;
            }
            if ancestor {
                for update in s.cancel_active_compactions("Cancelled: branch ended") {
                    publisher.emit(id, update, None).await?;
                }
                s.v2.activity = Default::default();
                s.v2.tools = Default::default();
                s.v2.subagents.leave_ancestor();
            }
        }
        if !standalone && !publisher.outbox.replay_fits(HELD_BYTES) {
            step(publisher.outbox.drained()).await?;
        }
        Ok((states, publisher, order))
    }
}

impl Gateway {
    pub(super) fn current_live_read(&self, id: &str, token: u64) -> bool {
        match (self.resumes.get(id), self.sessions.get(id)) {
            (Some(pending), _) => pending.preparing(token),
            (_, Some(Slot::Loading(loading))) => loading.preparation == token,
            (_, Some(Slot::Ready(session))) => session
                .v2
                .switching
                .as_ref()
                .is_some_and(|sw| sw.token == token),
            (_, None) => false,
        }
    }

    pub(super) fn static_replay(
        &self,
        stream: crate::outbox::Stream,
        generation: u64,
    ) -> Publisher {
        self.publisher_at(Source::Static(stream, Default::default()), generation)
    }

    fn publisher(&self, source: Source) -> Publisher {
        self.publisher_at(source, self.rpc.generation())
    }

    fn publisher_at(&self, source: Source, generation: u64) -> Publisher {
        Publisher {
            outbox: self.outbox.clone(),
            incoming: self.incoming.clone(),
            generation,
            source,
        }
    }

    pub(super) fn update_v2(&mut self, id: &str, update: Update) -> Result<(), Error> {
        let session = match self.sessions.get_mut(id) {
            Some(Slot::Ready(s)) => Some(s.as_mut()),
            _ => None,
        };
        self.outbox
            .encode_update(id, update)?
            .publish(&self.cx, &self.outbox, session, None)
    }

    pub(super) async fn deliver_frame(&mut self, id: &str, mut frame: Frame) -> Result<(), Error> {
        if frame.ack.is_closed() && frame.data.child {
            return Ok(());
        }
        let mut replayed = None;
        match &frame.source {
            Source::Child(rx) => {
                if self.resumes.contains_key(id)
                    || self.closing.contains_key(id)
                    || !matches!(rx.has_changed(), Ok(false))
                {
                    return Ok(());
                }
            }
            Source::Static(stream, shown) => {
                let outbox = self.outbox.history();
                let mut shown = shown.lock().unwrap();
                let result = if frame.ack.is_closed()
                    || shown.duplicate(&frame.data.notification.update)
                {
                    Ok(None)
                } else if outbox.replay_fits(frame.data.size) {
                    stream
                        .publish(|| {
                            let track = !matches!(
                                frame.data.notification.update,
                                Update::ToolCallUpdate(_)
                            );
                            frame
                                .data
                                .publish(&self.cx, &outbox, None, track.then_some(&mut shown))
                        })
                        .map(|()| None)
                } else {
                    Ok(Some(frame.data))
                };
                let _ = frame.ack.send(result);
                return Ok(());
            }
            Source::Replay(token) => {
                let Some(pending) = self.resumes.get_mut(id).filter(|p| p.preparing(*token)) else {
                    return Ok(());
                };
                if let Some(seq) = frame.data.fact {
                    if let Some(Slot::Ready(s)) = self.sessions.get_mut(id) {
                        match frame.data.notification.update {
                            Update::ToolCallUpdate(call) if s.v2.tools.remember(&call) => {
                                pending.update(Update::ToolCallUpdate(call), Some(seq))?;
                            }
                            Update::CompactionUpdate(end) => {
                                s.v2.compactions.insert(end.compaction_id.to_string(), end);
                            }
                            _ => {}
                        }
                    }
                    let _ = frame.ack.send(Ok(None));
                    return self.check_resume_buffer(id).await;
                }
                if pending.cancelled() || self.closing.contains_key(id) {
                    let _ = frame.ack.send(Err(Error::request_cancelled()));
                    return Ok(());
                }
                replayed = Some(&mut pending.held);
            }
            Source::Image(stop) => {
                if stop.is_cancelled() {
                    return Ok(());
                }
                if let Some(pending) = self.resumes.get_mut(id) {
                    if pending.held.fits(frame.data.size, 1) {
                        pending.held.bytes += frame.data.size;
                        pending
                            .held
                            .output
                            .push_back(Output::Image(stop.clone(), frame.data));
                        let _ = frame.ack.send(Ok(None));
                        return self.check_resume_buffer(id).await;
                    }
                    let token = pending.token;
                    self.finish_resume(id.to_owned(), token, Err(busy()))
                        .await?;
                    self.resume_cleaned(id, token).await?;
                    if stop.is_cancelled() {
                        return Ok(());
                    }
                }
            }
        }
        let content = frame.data.child && frame.data.handoff.is_none();
        let outbox = if replayed.is_some() && !frame.data.child {
            &self.outbox.parent_replay()
        } else {
            &self.outbox
        };
        let fits = match frame.source {
            Source::Image(_) => outbox.image_fits(frame.data.size),
            _ => outbox.fits(frame.data.size, content),
        };
        let retry = if fits {
            let handoff = frame.data.handoff.take();
            let session = match self.sessions.get_mut(id) {
                Some(Slot::Ready(s)) => Some(s.as_mut()),
                _ => None,
            };
            let shown = replayed.map(|held| held.start_replay(session.as_deref()));
            if let Some(shown) = &shown
                && !frame.data.child
                && shown.duplicate(&frame.data.notification.update)
            {
                let _ = frame.ack.send(Ok(None));
                return Ok(());
            }
            frame.data.publish(&self.cx, outbox, session, shown)?;
            if let Some(reader) = handoff {
                self.resumes
                    .get_mut(id)
                    .unwrap()
                    .held
                    .readers
                    .insert(reader.child.clone(), reader);
            }
            if let Some(position) = frame.position
                && let Some(Slot::Ready(s)) = self.sessions.get_mut(id)
                && position.branch == s.projection.branch
            {
                s.projection.replayed_text(
                    &position.request,
                    position.thought,
                    position.characters,
                );
            }
            None
        } else {
            Some(frame.data)
        };
        let _ = frame.ack.send(Ok(retry));
        Ok(())
    }

    pub(super) fn load_image(&mut self, id: String, input: String, read: prompts::ImageRead) {
        let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) else {
            return;
        };
        if s.removal == Some(Removal::Closed) {
            return;
        }
        let stop = CancellationToken::new();
        s.images
            .reads
            .insert(input.clone(), (read.clone(), stop.clone().drop_guard()));
        if s.v2.switching.as_ref().is_some_and(Switch::reconnecting) {
            return;
        }
        let connection = s.images.connection.clone();
        let serial = s.images.serial.clone();
        let rpc = self.rpc.clone();
        let publisher = self.publisher(Source::Image(stop.clone()));
        let shutdown = self.work_stop.clone();
        self.tasks.spawn(async move {
            tokio::select! {
                biased;
                ()=shutdown.cancelled()=>{},
                ()=stop.cancelled()=>{},
                ()=connection.cancelled()=>{},
                ()=async {
                    let _permit = match &read {
                        prompts::ImageRead::Tool { deadline, .. } => {
                            tokio::time::timeout_at(*deadline, serial.lock()).await.ok()
                        }
                        prompts::ImageRead::User(_) => Some(serial.lock().await),
                    };
                    if publisher.generation != rpc.generation() {
                        return;
                    }
                    let update=read.load(ReplayReader{rpc:&rpc,static_read:None},&id,input.clone()).await.expect("live images use placeholders");
                    if publisher.emit(&id,update,None).await.is_err()
                        && publisher.generation==rpc.generation()
                    {
                        let failed = Work::ImageFailed(id, input, stop.clone());
                        let _ = publisher.incoming.send(Incoming::Work(
                            publisher.generation, Box::new(failed)
                        )).await;
                    }
                }=>{},
            }
        });
    }

    pub(super) fn reconnect(&mut self, id: String, same_instance: bool) {
        if let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) {
            if let Some(scope) = &mut s.usage_scope {
                scope.resume(None, &s.projection.branch, s.projection.through);
            }
            if !same_instance {
                s.v2.restart();
            }
            let switch = s.v2.switching.get_or_insert_default();
            switch.reconnect = Some(Reconnect::Attach(same_instance));
            switch.post_fork = false;
            self.sync(id, None, false);
        }
    }
    pub(super) fn begin_switch(&mut self, id: String, branch: Option<String>) {
        if let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) {
            if let Some(branch) = &branch {
                s.v2.observe_default(branch);
                s.v2.select_branch(branch, s.v2.default_through);
            }
            if let Some(switch) = &mut s.v2.switching {
                switch.refresh |= switch.reconnect.take().is_some();
            }
        }
        let retry = branch.is_none();
        self.sync(id, branch, retry);
    }

    fn sync(&mut self, id: String, branch: Option<String>, retry: bool) {
        let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) else {
            return;
        };
        self.next_preparation += 1;
        let token = self.next_preparation;
        let switch = s.v2.switching.get_or_insert_default();
        switch.token = token;
        if std::mem::take(&mut switch.stale) {
            match switch.reconnect {
                Some(Reconnect::Attach(_)) => {}
                Some(Reconnect::History(_)) => switch.reconnect = Some(Reconnect::Attach(true)),
                None => switch.refresh = true,
            }
        }
        let cwd = s.cwd.clone();
        let rpc = self.rpc.clone();
        let reconnect = switch.reconnect;
        let receipts = s.v2.for_snapshot(&s.projection.branch);
        let current = s.projection.branch.clone();
        let after = s.projection.through;
        let questions = s.config.methods.contains("session.question.pending");
        let tool_live = s
            .config
            .methods
            .contains(dim_agent_types::TOOL_LIVE_FEATURE);
        let turn_ids = s.turn_ids;
        let mcp = self.mcp.clone();
        let reads = self.live_reads(token);
        self.spawn_generation(reads.generation, async move {
            let result = async {
                if retry {
                    tokio::time::sleep(RETRY).await;
                }
                match reconnect {
                    Some(Reconnect::Attach(_)) => {
                        let (attached, tree) =
                            step(attach_history(&rpc, &id, Some(cwd), None, None)).await?;
                        step(mcp.ensure(&id)).await?;
                        let branch = default_branch(tree.as_ref(), &attached).to_owned();
                        let mut pages = Vec::new();
                        if questions {
                            let skip = (branch == current).then_some(branch.as_str());
                            open_questions(&rpc, &id, tree.as_ref(), skip, &mut pages).await?;
                        }
                        if tool_live {
                            let read_branch = (branch == current).then_some(branch.as_str());
                            read_open_live(
                                &rpc,
                                &id,
                                read_branch,
                                tree.as_ref(),
                                questions,
                                &reads,
                            )
                            .await?;
                        }
                        Ok(SyncResult::Attached(
                            Box::new(attached),
                            branch,
                            tree.as_ref().map_or(0, default_through),
                            pages,
                        ))
                    }
                    Some(Reconnect::History(through)) => {
                        let (events, through, next) =
                            step(catch_up(&rpc, &id, &current, after, through)).await?;
                        let recovered = if next.is_none() {
                            let mut recovered = receipts.interrupted;
                            recovered.retries_only();
                            recovered
                                .lookup(&rpc, &id, &current, after, Some(through), turn_ids)
                                .await?;
                            recovered
                        } else {
                            Default::default()
                        };
                        Ok(SyncResult::History(events, through, next, recovered))
                    }
                    None => {
                        let branch = match branch {
                            Some(branch) => branch,
                            None => directory(&rpc, &id)
                                .await?
                                .default_branch_id
                                .ok_or_else(Error::internal_error)?,
                        };
                        let config = branch_config(&rpc, &id, &branch, None).await?;
                        snapshot(
                            &rpc,
                            &id,
                            &branch,
                            cwd,
                            config,
                            (None, None, None),
                            None,
                            receipts,
                            turn_ids,
                            &reads,
                        )
                        .await
                        .map(|(snapshot, _)| SyncResult::Snapshot(snapshot))
                    }
                }
            }
            .await;
            #[cfg(feature = "testing")]
            if matches!(
                result,
                Ok(SyncResult::History(..) | SyncResult::Snapshot(_))
            ) {
                crate::lookup_gate::pause(&format!("snapshot:{id}")).await;
            }
            Work::Switched(id, token, result)
        });
    }

    fn wait_for_delivery(&mut self, id: String, token: u64, result: SyncResult) {
        let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) else {
            return;
        };
        let size = s.v2.delivery.frames[0].size;
        s.v2.switching.as_mut().unwrap().deferred = Some(Box::new(result));
        let outbox = self.outbox.clone();
        self.spawn(async move {
            let ready = outbox.wait_for_capacity(size).await;
            Work::Switched(id, token, ready.map(|_| SyncResult::Live))
        });
    }

    pub(super) async fn switched(
        &mut self,
        id: String,
        token: u64,
        result: Result<SyncResult, Error>,
    ) -> Result<(), Error> {
        let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) else {
            return Ok(());
        };
        let Some(switch) = s.v2.switching.as_mut().filter(|v| v.token == token) else {
            return Ok(());
        };
        let result = result.map(|page| switch.deferred.take().map_or(page, |saved| *saved));
        if !s.flush_delivery(&self.cx, &self.outbox)?
            && let Ok(page) = result
        {
            self.wait_for_delivery(id, token, page);
            return Ok(());
        }
        if let Err(e) = &result
            && (e.code == crate::protocol::session_not_found(&id).code
                || e.data
                    .as_ref()
                    .is_some_and(|d| d["nativeAppError"] == "session_closed"))
        {
            return self
                .notice(
                    "session.closed".into(),
                    encode_native(SessionId { session_id: &id })?,
                )
                .await;
        }
        let failed = result
            .as_ref()
            .is_err_and(|error| degradable(error) && self.rpc.ready());
        if failed {
            s.send_cancellation_warnings(&self.cx, &self.outbox, &id)?;
        }
        let switch = s.v2.switching.as_mut().unwrap();
        if s.removal.is_some() && !switch.reconnecting() {
            s.v2.switch_pending = true;
        } else if switch.stale && !switch.reconnecting() {
            let branch = match result {
                Ok(SyncResult::Snapshot(snapshot)) => snapshot.default,
                _ => None,
            };
            self.begin_switch(id, branch);
            return Ok(());
        } else {
            match result {
                Err(error) => {
                    if failed {
                        s.v2.fail_switch(error)?;
                    }
                    self.sync(id, None, true);
                    return Ok(());
                }
                Ok(SyncResult::Attached(..) | SyncResult::Live)
                    if switch.stale && !switch.closed() =>
                {
                    self.sync(id, None, false);
                    return Ok(());
                }
                Ok(SyncResult::Attached(..)) if switch.closed() => {}
                Ok(SyncResult::Attached(attached, branch, confirmed, pages)) => {
                    s.v2.default_through = s.v2.default_through.max(confirmed);
                    let Some(Reconnect::Attach(same)) = switch.reconnect else {
                        unreachable!()
                    };
                    s.grantable = attached.origin.as_deref().is_some_and(|o| o != "internal")
                        && attached.parent_session_id.is_none();
                    s.agent_id = attached.agent_id;
                    let moved = branch != s.projection.branch;
                    switch.reconnect = Some(Reconnect::History(None));
                    s.v2.select_branch(&branch, confirmed);
                    if moved {
                        s.questions = Default::default();
                        s.question_through.clear();
                    } else {
                        let stale: HashSet<_> = s
                            .questions
                            .calls()
                            .filter(|q| q.branch_id != branch)
                            .map(|q| q.branch_id.clone())
                            .collect();
                        for old in stale {
                            s.questions.clear_branch(&old);
                        }
                        s.question_through.retain(|b, _| b == &branch);
                    }
                    s.merge_questions(pages);
                    if !same && !moved {
                        s.v2.activity.mark_compactions_for_retirement();
                    }
                    self.title(
                        &id,
                        attached.title,
                        attached.title_revision,
                        attached.title_source,
                    )
                    .await?;
                    if moved {
                        self.begin_switch(id, Some(branch));
                    } else {
                        self.sync(id, None, false);
                    }
                    return Ok(());
                }
                Ok(SyncResult::Live) => {}
                Ok(SyncResult::History(mut events, through, next, recovered)) => {
                    let branch = s.projection.branch.clone();
                    while let Some(event) = events.pop_front() {
                        self.project_event(EventNotice {
                            usage_source: None,
                            session_id: id.clone(),
                            branch_id: branch.clone(),
                            event,
                        })
                        .await?;
                        let Some(Slot::Ready(s)) = self.sessions.get(&id) else {
                            return Ok(());
                        };
                        if s.v2.switching.as_ref().is_none_or(|sw| sw.token != token) {
                            return Ok(());
                        }
                        if !s.v2.delivery.frames.is_empty() {
                            self.wait_for_delivery(
                                id,
                                token,
                                SyncResult::History(events, through, next, recovered),
                            );
                            return Ok(());
                        }
                    }
                    let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) else {
                        return Ok(());
                    };
                    s.projection.through = next.unwrap_or(through);
                    let switch = s.v2.switching.as_mut().unwrap();
                    if !switch.closed() && (switch.stale || next.is_some()) {
                        switch.reconnect = Some(Reconnect::History(Some(through)));
                        self.sync(id, None, false);
                        return Ok(());
                    }
                    s.v2.tools.recover(recovered);
                    for update in s.v2.tools.release() {
                        s.send_update(&self.cx, &self.outbox, &id, update)?;
                    }
                    for update in s.retire_compactions() {
                        s.send_update(&self.cx, &self.outbox, &id, update)?;
                    }
                    s.v2.adopt_progress(&s.projection);
                    self.update_configured(&id).await?;
                    #[cfg(feature = "testing")]
                    if crate::lookup_gate::pause(&format!(
                        "history:{}:{id}",
                        tokio::runtime::Handle::current().id()
                    ))
                    .await
                    {
                        self.outbox.notify(
                            &self.cx,
                            "_test/history_complete",
                            encode_native(SessionId { session_id: &id })?,
                        )?;
                    }
                }
                Ok(SyncResult::Snapshot(mut snapshot)) => {
                    s.v2.submitted.extend(snapshot.session.v2.submitted.drain());
                    if let Some(branch) = &snapshot.default
                        && branch != &snapshot.session.projection.branch
                    {
                        self.begin_switch(id, Some(branch.clone()));
                        return Ok(());
                    }
                    let moved = s.projection.branch != snapshot.session.projection.branch;
                    let refresh = switch.refresh;
                    let Snapshot {
                        mut session,
                        questions,
                        checked_subagent_branches,
                        ..
                    } = snapshot;
                    let snapshot_is_current = switch.held.output.iter().all(|item| {
                        matches!(item, Output::Notice(method, params)
                            if (matches!(
                                method.as_str(),
                                "session.event" | "session.display" | "session.model.progress"
                            ) && params["branchId"]
                                .as_str()
                                .is_some_and(|branch| branch != session.projection.branch)
                                && !default_changed(method, params))
                                || (params["branchId"] == session.projection.branch
                                    && notice_event(method, params)["sequence"]
                                        .as_u64()
                                        .is_some_and(|seq| seq <= session.projection.through)))
                    });
                    let held_compactions: Vec<_> = if moved || refresh {
                        switch
                            .held
                            .output
                            .iter()
                            .filter_map(|item| {
                                let Output::Notice(method, params) = item else {
                                    return None;
                                };
                                if !matches!(method.as_str(), "session.event" | "session.display") {
                                    return None;
                                }
                                let notice = decode_event(method, params).ok()?;
                                (notice.branch_id == s.projection.branch
                                    && (moved
                                        || notice.event.sequence <= session.projection.through)
                                    && matches!(
                                        notice.event.content,
                                        EventContent::Compaction(_)
                                            | EventContent::CompactionSummary(_)
                                    ))
                                .then_some(notice.event)
                            })
                            .collect()
                    } else {
                        Vec::new()
                    };
                    let before = s.snapshot(None);
                    for update in s.v2.tools.release() {
                        s.send_update(&self.cx, &self.outbox, &id, update)?;
                    }
                    if moved || refresh {
                        if moved {
                            s.v2.switching.as_mut().unwrap().moved = true;
                        }
                        let reopening = s.v2.close_report.take().is_some();

                        let mut old = Vec::new();
                        let mut images = Vec::new();
                        for event in &held_compactions {
                            old.extend(s.activity_v2(event, &mut images));
                        }
                        s.adopt_outcomes(&mut session, false);
                        old.extend(if moved {
                            s.switch_v2()
                        } else {
                            s.refresh_compactions(&session.v2.activity)
                        });
                        let old_settled = old.iter().any(|u| matches!(u, Update::StateUpdate(_)));
                        let held_live =
                            std::mem::take(&mut s.v2.switching.as_mut().unwrap().held.live);
                        let subagent_sent = s.v2.subagents.adopt(
                            std::mem::take(&mut session.v2.subagents),
                            &checked_subagent_branches,
                        );
                        s.adopt(*session, questions);
                        self.apply_live_set(&id, held_live);
                        let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) else {
                            return Ok(());
                        };
                        if snapshot_is_current {
                            s.interaction_update(
                                &id,
                                &self.interactions,
                                InteractionChange::Snapshot,
                            );
                        }
                        for update in old {
                            s.send_update(&self.cx, &self.outbox, &id, update)?;
                        }
                        let updates = s.reconcile_v2(Exit::Switch);
                        let announced = !updates.is_empty() || !subagent_sent.is_empty();
                        for update in updates {
                            s.send_update(&self.cx, &self.outbox, &id, update)?;
                        }
                        for sent in subagent_sent {
                            s.send_subagent(&self.cx, &self.outbox, &id, sent)?;
                        }
                        let current = s.snapshot(None);
                        let report = if old_settled {
                            s.active_v2() || announced
                        } else {
                            reopening || before != current
                        };
                        if report && let Some(update) = current {
                            s.send_update(&self.cx, &self.outbox, &id, update)?;
                        }
                        self.update_configured(&id).await?;
                    } else if let Some(current) =
                        s.snapshot(None).filter(|u| Some(u) != before.as_ref())
                    {
                        s.send_update(&self.cx, &self.outbox, &id, current)?;
                    }
                }
            }
        }
        let mut member_approvals = Vec::new();
        while let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) {
            let Some(switch) = s.v2.switching.as_mut().filter(|sw| sw.token == token) else {
                return Ok(());
            };
            if !s.v2.delivery.frames.is_empty() {
                self.wait_for_delivery(id, token, SyncResult::Live);
                return Ok(());
            }
            match switch.held.output.pop_front() {
                Some(Output::Notice(method, params)) => {
                    if method == "session.closed" {
                        return self.notice(method, params).await;
                    }
                    self.dispatch_notice(method, params).await?;
                }
                Some(Output::MemberApproval(ready)) => member_approvals.push(ready),
                _ => break,
            }
        }
        let mut branch_moved = false;
        let mut post_fork = false;
        if let Some(Slot::Ready(s)) = self.sessions.get_mut(&id)
            && let Some(finished) = s.v2.switching.take_if(|switch| switch.token == token)
        {
            for update in s.reconcile_v2(Exit::Settled) {
                s.send_update(&self.cx, &self.outbox, &id, update)?;
            }
            branch_moved = finished.moved;
            let reload_images = finished.reconnecting() || finished.refresh;
            post_fork = finished.post_fork;
            if s.removal.is_none() {
                s.v2.selected = None;
                s.v2.switch_pending = false;
            }
            self.apply_live_set(&id, finished.held.live);
            let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) else {
                return Ok(());
            };
            if let Some(update) =
                s.interaction_update(&id, &self.interactions, InteractionChange::Resumed)
            {
                s.send_update(&self.cx, &self.outbox, &id, update)?;
            }
            if s.removal.is_none()
                && let Some(notice) = s.v2.view_notice()
            {
                s.send_update(&self.cx, &self.outbox, &id, notice)?;
            }
            if !s.v2.switch_pending {
                for sent in s.v2.subagents.settled(
                    &s.projection.branch,
                    self.rpc.supports(prompts::subagents::CANCEL),
                ) {
                    s.send_subagent(&self.cx, &self.outbox, &id, sent)?;
                }
            }
            s.send_cancellation_warnings(&self.cx, &self.outbox, &id)?;
            if matches!(s.v2.directories, Some(DirectoryNotice::Lost)) {
                s.v2.directories = None;
                let warning = v2::Notice::new(
                    v2::NoticeSeverity::Warning,
                    concat!(
                        "Additional directories were lost when the server restarted. ",
                        "Reopen the session with the full list to use them again."
                    ),
                );
                s.send_update(&self.cx, &self.outbox, &id, Update::Notice(warning))?;
            }
            if reload_images || s.images.connection.is_cancelled() {
                s.images.connection = CancellationToken::new();
                for (input, (mut read, _)) in std::mem::take(&mut s.images.reads) {
                    if let prompts::ImageRead::Tool { deadline, .. } = &mut read {
                        *deadline = tokio::time::Instant::now() + prompts::tools::IMAGE_READ_LIMIT;
                    }
                    self.load_image(id.clone(), input, read);
                }
            }
            self.commands(&id)?;
        }
        #[cfg(feature = "testing")]
        crate::lookup_gate::pause(&format!("switched:{id}")).await;
        if branch_moved {
            self.clear_suggestion(&id)?;
        }
        if let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) {
            s.usage_pending = None;
            s.usage_again = false;
        }
        self.goal_settle(&id, None)?;
        self.usage(&id);
        if !post_fork || branch_moved {
            self.rate_limits_refresh(&id);
        }
        for ready in member_approvals {
            self.dispatch_member_approval(ready)?;
        }
        self.questions(&id);
        self.drain_post_fork(&id)?;
        self.drive_prompts_v2(id)
    }

    fn drain_post_fork(&mut self, id: &str) -> Result<(), Error> {
        let Some(Slot::Ready(s)) = self.sessions.get_mut(id) else {
            return Ok(());
        };
        if s.v2.switching.is_some() || s.v2.after_fork.is_empty() {
            return Ok(());
        }
        let queued = std::mem::take(&mut s.v2.after_fork);
        for (request, reply) in queued {
            if reply.cancellation().is_cancelled() {
                reply.respond_with_error(Error::request_cancelled())?;
                continue;
            }
            let configure = request.method == "session/set_config_option";
            self.request(request, reply)?;
            if configure
                && let Some(Slot::Ready(s)) = self.sessions.get_mut(id)
                && s.configuring
            {
                s.v2.after_fork_configuring = true;
            }
        }
        Ok(())
    }

    pub(super) fn resume_v2(
        &mut self,
        (mut args, prompt): Request,
        reply: Responder,
    ) -> Result<(), Error> {
        let id = args.session_id.to_string();
        let mut rpc = self.rpc.clone();
        if let Err(error) = rpc.pin_connection() {
            return reply.respond_with_error(error);
        }
        let mut ids = HashSet::new();
        if let Err(error) = self.establishment(&rpc, &args.cwd.0, &args.additional_directories) {
            return reply.respond_with_error(error);
        }
        if !matches!(args.replay_from, None | Some(v2::ReplayFrom::Start(_)))
            || !args.config_options.is_empty() && !self.options_supported()
            || args.config_options.iter().any(|item| {
                !ids.insert(&item.config_id)
                    || matches!(item.value, v2::SessionConfigOptionValue::Other(_))
            })
            || !args.mcp_servers.is_empty() && !self.mcp.supported()
        {
            return reply.respond_with_error(Error::invalid_params());
        }
        if self.reading_history(&id) {
            return reply.respond_with_error(busy());
        }
        let changing_setup = prompt.is_some() || rpc.supports(DIRECTORIES);
        if let Some(close) = self.closing.get_mut(&id) {
            if close.method == "session.delete" {
                return reply.respond_with_error(self.missing(id));
            }
            if close.queued.is_some() {
                return reply.respond_with_error(Error::invalid_request());
            }
            let deadline = self.close_deadline(&id);
            self.closing.get_mut(&id).unwrap().queued = Some(((args, prompt), reply, deadline));
            return Ok(());
        }
        if let Some(pending) = self.resumes.get(&id) {
            return reply.respond_with_error(match pending.phase {
                Phase::Preparing(_) if changing_setup || pending.changing_setup => busy(),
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
            changing_setup,
            rpc.supports("mcp.temporary.stdio"),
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
        let mut children = children::Resume::default();
        self.resumes.insert(
            id.clone(),
            Pending {
                token,
                reply,
                phase: Phase::Preparing(staged.clone()),
                stop: stop.clone(),
                child_stop: children.stop.clone(),
                held: Held::default(),
                replay: args.replay_from.is_some(),
                changing_setup,
                has_directories: !args.additional_directories.is_empty(),
            },
        );
        let goals = self.goals();
        let turn_ids = self.declarations.fork_at_turn;
        let (active, receipts) = match self.sessions.get_mut(&id) {
            Some(Slot::Ready(s)) => {
                if let Some(idle) = s.stop_waiting_for_images() {
                    s.send_update(&self.cx, &self.outbox, &id, idle)?;
                }
                s.config_delivery = ConfigDelivery::Held;
                if children::enabled(&self.rpc) {
                    children.previous = s.v2.subagents.previous_members();
                }
                let branch = s.projection.branch.as_str();
                (
                    Some(ActiveResume {
                        branch: branch.into(),
                        through: s.projection.through,
                        goal: s.config.methods.contains("session.goal.get"),
                        tool_live: s
                            .config
                            .methods
                            .contains(dim_agent_types::TOOL_LIVE_FEATURE),
                        questions: s.config.methods.contains("session.question.pending"),
                    }),
                    s.v2.for_snapshot(branch),
                )
            }
            _ => Default::default(),
        };
        let replay = args
            .replay_from
            .is_some()
            .then(|| self.publisher(Source::Replay(token)));
        let reads = LiveReads {
            generation: rpc.generation(),
            ..self.live_reads(token)
        };
        self.spawn_generation(reads.generation, async move {
            let result = tokio::select! {
                biased;
                _=stop.cancelled()=>Err(rpc::unavailable()),
                _=cancel.cancelled()=>Err(Error::request_cancelled()),
                result=async {
                    let ready = prepare(
                        &rpc, &id, args, replay, prompt, children, &staged, active, receipts,
                        goals, turn_ids, &reads,
                    ).await?;
                    if matches!(ready.state, ResumeState::Live(..)) {
                        step(staged.ensure(&id)).await?;
                    }
                    Ok(ready)
                }=>result,
            };
            Work::Resumed(id, token, result)
        });
        Ok(())
    }

    pub(super) async fn disconnect_resume(&mut self, id: &str) -> Result<(), Error> {
        if let Some(pending) = self.resumes.remove(id) {
            pending.stop.cancel();
            pending.reply.respond_with_error(rpc::unavailable())?;
            if self.sessions.contains_key(id) {
                self.withdraw_interactions(id);
                self.release_held(id, pending.held).await?;
            }
        }
        Ok(())
    }

    pub(super) fn abort_resumes(&mut self) -> Result<(), Error> {
        for (id, pending) in self.resumes.drain() {
            if let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) {
                s.config_delivery = ConfigDelivery::Live;
            }
            pending.stop.cancel();
            pending.reply.respond_with_error(rpc::unavailable())?;
        }
        Ok(())
    }

    pub(super) async fn check_resume_buffer(&mut self, id: &str) -> Result<(), Error> {
        let Some(pending) = self.resumes.get(id) else {
            return Ok(());
        };
        if pending.held.bytes >= HELD_BYTES / 2 || pending.held.output.len() >= HELD_COUNT / 2 {
            pending.child_stop.cancel();
        }
        if !pending.held.fits(0, 0) {
            let token = pending.token;
            self.finish_resume(id.to_owned(), token, Err(busy()))
                .await?;
            self.resume_cleaned(id, token).await?;
        }
        Ok(())
    }

    async fn release_held(&mut self, id: &str, mut held: Held) -> Result<(), Error> {
        let partial = held.replayed.is_some();
        if let Some(shown) = &mut held.replayed
            && let Some(Slot::Ready(s)) = self.sessions.get_mut(id)
        {
            for record in s.v2.tools.missing_background(shown, shown.background()) {
                Encoded::open(id, record, false)?.publish(
                    &self.cx,
                    &self.outbox,
                    Some(s),
                    Some(shown),
                )?;
            }
        }
        let (requests, member_approvals) = self.drain_held(id, held).await?;
        if let Some(Slot::Ready(s)) = self.sessions.get_mut(id) {
            for update in s.reconcile_v2(Exit::Partial) {
                let frame = self.outbox.encode_update(id, update)?;
                s.publish_update(&self.cx, &self.outbox, frame)?;
            }
            if partial
                && let Some(Update::StateUpdate(current)) = s.snapshot(None)
                && current
                    .background()
                    .is_some_and(|list| list != s.v2.delivery.shown.background())
            {
                s.send_update(&self.cx, &self.outbox, id, Update::StateUpdate(current))?;
            }
        }
        for request in requests {
            self.spawn(request);
        }
        for ready in member_approvals {
            self.dispatch_member_approval(ready)?;
        }
        Ok(())
    }

    async fn drain_held(
        &mut self,
        id: &str,
        mut held: Held,
    ) -> Result<
        (
            Vec<impl Future<Output = Work> + use<>>,
            Vec<Box<MemberApprovalReady>>,
        ),
        Error,
    > {
        let mut requests = Vec::new();
        let mut member_approvals = Vec::new();
        let mut waiting = Vec::new();
        let mut child_warnings = Vec::new();
        if let Some(shown) = held.replayed
            && let Some(Slot::Ready(s)) = self.sessions.get_mut(id)
        {
            s.v2.activity
                .inline
                .retain(|id, _| !shown.messages.contains(id));
            s.v2.delivery.shown = shown;
            s.accept_readers(&mut held.readers);
        }
        for output in held.output {
            let Some(Slot::Ready(s)) = self.sessions.get_mut(id) else {
                return Ok((requests, member_approvals));
            };
            let shown = &s.v2.delivery.shown;
            match output {
                Output::Notice(method, params) if method == "approval.request" => {
                    requests.extend(self.prepare_approval(decode_native(params)?));
                }
                Output::MemberApproval(ready) => member_approvals.push(ready),
                Output::Notice(method, params) => self.deliver_notice(method, params).await?,
                Output::Image(stop, data) => {
                    if stop.is_cancelled() {
                        continue;
                    }
                    if waiting.is_empty() && self.outbox.image_fits(data.size) {
                        data.publish(&self.cx, &self.outbox, Some(s), None)?;
                    } else {
                        let publisher = self.publisher(Source::Image(stop.clone()));
                        waiting.push((publisher, stop, data));
                    }
                }
                Output::Usage(update) => {
                    self.outbox
                        .notify(&self.cx, "_lody/session/usage_update", update)?
                }
                Output::Tool(sequence, tool) => {
                    if shown
                        .card(&tool.tool_call_id.0)
                        .is_none_or(|(seq, _)| *seq < sequence)
                    {
                        s.send_update(&self.cx, &self.outbox, id, Update::ToolCallUpdate(*tool))?;
                    }
                }
                Output::Compaction(sequence, compaction) => {
                    if sequence > s.projection.through {
                        s.send_update(
                            &self.cx,
                            &self.outbox,
                            id,
                            Update::CompactionUpdate(*compaction),
                        )?;
                    }
                }
                Output::Update(mut update) => {
                    if let Update::StateUpdate(state) = &mut *update {
                        let list = match state {
                            v2::StateUpdate::Running(r) => &mut r.background,
                            v2::StateUpdate::Idle(r) => &mut r.background,
                            v2::StateUpdate::RequiresAction(r) => &mut r.background,
                            v2::StateUpdate::Unknown(r) => &mut r.background,
                            _ => unreachable!(),
                        };
                        if let Some(list) = list {
                            list.retain(|item| match item {
                                v2::BackgroundWork::ToolCall(t) => {
                                    shown.card(&t.tool_call_id.0).is_some()
                                }
                                v2::BackgroundWork::Subagent(_) => false,
                                _ => true,
                            });
                            list.extend(s.v2.subagents.background());
                        }
                        if s.v2.activity.reported && shown.last.as_ref() == Some(state) {
                            continue;
                        }
                        s.v2.activity.reported = true;
                    }
                    s.send_update(&self.cx, &self.outbox, id, *update)?;
                }
                Output::ChildWarning(child, request) => child_warnings.push((child, request)),
                Output::SubagentEvent(current, branch, event) => {
                    if current && event.sequence <= s.projection.through {
                        continue;
                    }
                    let sent = s.subagent_updates(id, (!current).then_some(&branch), &event);
                    for item in sent {
                        s.send_subagent(&self.cx, &self.outbox, id, item)?;
                    }
                }
                Output::Content(event, turn) => {
                    if event.sequence <= s.projection.through {
                        continue;
                    }
                    let images = s.live_images(&event, turn.as_deref());
                    let mut updates = s.content_v2(&event, turn.as_deref());
                    updates.extend(s.advance_preview_v2(&event, turn.as_deref()));
                    s.projection.through = event.sequence;
                    for update in updates {
                        s.send_update(&self.cx, &self.outbox, id, update)?;
                    }
                    for (input, user) in images {
                        self.load_image(id.into(), input, user);
                    }
                }
            }
        }
        self.apply_live_set(id, held.live);
        if let Some(Slot::Ready(s)) = self.sessions.get_mut(id) {
            for (child, request) in child_warnings {
                if s.removal != Some(Removal::Closed) && request.upgrade().is_some() {
                    s.send_child_update(
                        &self.cx,
                        &self.outbox,
                        &child,
                        prompts::cancellation_warning(),
                    )?;
                }
            }
            if !waiting.is_empty() {
                let connection = s.images.connection.clone();
                let shutdown = self.work_stop.clone();
                let id = id.to_owned();
                self.tasks.spawn(async move {
                    for (publisher, stop, data) in waiting {
                        tokio::select! {
                            biased;
                            ()=connection.cancelled()=>return,
                            ()=shutdown.cancelled()=>return,
                            ()=stop.cancelled()=>continue,
                            _=publisher.send(&id,data,None)=>{}
                        }
                    }
                });
            }
            if let Some(through) = s.v2.delivery.through.take() {
                s.projection.through = s.projection.through.max(through);
            }
            if std::mem::replace(&mut s.config_delivery, ConfigDelivery::Live)
                == ConfigDelivery::Changed
            {
                self.update_configured(id).await?;
            }
        }
        Ok((requests, member_approvals))
    }

    pub(super) async fn close_resume(&mut self, id: &str) -> Result<(), Error> {
        let Some(pending) = self.resumes.remove(id) else {
            return Ok(());
        };
        pending.stop.cancel();
        pending.reply.respond_with_error(self.missing(id.into()))?;
        if let Some(Slot::Ready(s)) = self.sessions.get_mut(id) {
            s.removal = Some(Removal::Closed);
            self.withdraw_interactions(id);
            self.release_held(id, pending.held).await?;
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
                let close = self.closing.get_mut(id).unwrap();
                close.stage = CloseStage::Sent;
                let stop = close.stop.token().clone();
                let id = id.to_owned();
                let rpc = self.rpc.clone();
                self.spawn(async move {
                    let result = Self::require_inactive(&rpc, "session.delete", &id).await;
                    Work::Closed { id, stop, result }
                });
                return Ok(());
            }
            return self.finish_close(id, Ok(()));
        }
        self.release_held(id, pending.held).await?;
        if let Some(Slot::Ready(s)) = self.sessions.get_mut(id)
            && s.removal.is_none()
            && s.v2.switch_pending
        {
            let branch = s.v2.selected_branch().map(str::to_owned);
            self.begin_switch(id.into(), branch);
        }
        if let Some(Slot::Ready(s)) = self.sessions.get_mut(id) {
            s.usage_pending = None;
            s.usage_again = false;
            if s.v2.switching.is_none()
                && let Some(update) =
                    s.interaction_update(id, &self.interactions, InteractionChange::Resumed)
            {
                s.send_update(&self.cx, &self.outbox, id, update)?;
            }
        }
        self.goal_settle(id, None)?;
        self.usage(id);
        self.rate_limits_refresh(id);
        self.questions(id);
        self.drive_prompts_v2(id.into())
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
        if let Err(error) = &result
            && error
                .data
                .as_ref()
                .is_some_and(|d| d["nativeAppError"] == "session_closed")
        {
            return self.session_closed(id, None).await;
        }
        let mut pending = self.resumes.remove(&id).unwrap();
        pending.stop.cancel();
        let result = if !self.rpc.ready() {
            Err(rpc::unavailable())
        } else if pending.cancelled() || self.closing.contains_key(&id) {
            Err(Error::request_cancelled())
        } else if matches!(
            self.sessions.get(&id),
            Some(Slot::Ready(s)) if s.v2.switch_pending
        ) || pending.held.output.iter().any(|item| match item {
            Output::Notice(method, params) => default_changed(method, params),
            _ => false,
        }) {
            Err(busy())
        } else {
            result
        };
        let result = result.and_then(|mut ready| {
            if let ResumeState::Snapshot(snapshot) = &mut ready.state
                && let Some(Slot::Ready(s)) = self.sessions.get(&id)
                && s.projection.branch == snapshot.session.projection.branch
            {
                let received = s.received_through();
                snapshot.states.retain(|(seq, _)| *seq > received);
                if s.has_command_v2() && pending.replay {
                    let mut replayed = None;
                    snapshot.states.retain_mut(|(_, update)| {
                        let Update::StateUpdate(v2::StateUpdate::Idle(idle)) = update else {
                            return true;
                        };
                        replayed = Session::merge_reason(replayed.take(), idle.stop_reason.take());
                        false
                    });
                    let activity = &mut snapshot.session.v2.activity;
                    activity.deferred = Session::merge_reason(replayed, activity.deferred.take());
                } else if pending.replay
                    && let Some(previous) = &s.v2.activity.deferred
                {
                    let mut reason =
                        snapshot
                            .states
                            .iter_mut()
                            .find_map(|(_, update)| match update {
                                Update::StateUpdate(v2::StateUpdate::Idle(idle)) => {
                                    Some(&mut idle.stop_reason)
                                }
                                _ => None,
                            });
                    if reason.is_none() && snapshot.session.active_v2() {
                        reason = Some(&mut snapshot.session.v2.activity.deferred);
                    }
                    if let Some(reason) = reason {
                        *reason = Session::merge_reason(Some(previous.clone()), reason.take());
                    }
                }
                let mut bytes = 0;
                for (_, update) in &snapshot.states {
                    bytes += size(update)?;
                }
                if !pending.held.fits(bytes, snapshot.states.len()) {
                    return Err(busy());
                }
                pending.held.output.extend(
                    snapshot
                        .states
                        .drain(..)
                        .map(|(_, update)| Output::Update(Box::new(update))),
                );
            }
            Ok(ready)
        });
        let Phase::Preparing(staged) = pending.phase else {
            unreachable!("only an open resume can finish preparation")
        };
        let ready = match result {
            Err(error) => {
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
            mut state,
            attached,
            goal,
        } = *ready;
        let mut latest_title = pending.held.take_title();
        HeldTitle::update(
            &mut latest_title,
            HeldTitle {
                title: attached.title,
                revision: attached.title_revision,
                source: attached.title_source,
            },
        );
        let mut reported: prompts::subagents::Reported = match &mut state {
            ResumeState::Snapshot(snapshot) => snapshot
                .replayed_children
                .drain()
                .map(|(child, title)| (child, (None, title)))
                .collect(),
            ResumeState::Live(..) => HashMap::new(),
        };
        let mut markers_sent = pending.held.readers.keys().cloned().collect();
        if let ResumeState::Snapshot(snapshot) = &mut state {
            pending.held.readers.extend(snapshot.cold_readers.drain());
        }
        let replay = pending.replay;
        if let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) {
            s.v2.subagents.cancel_supported = false;
        }
        if replay {
            if let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) {
                pending.held.start_replay(Some(s));
            }
            self.update_v2(&id, Update::ReplayComplete(v2::ReplayComplete::new()))?;
        }
        let mut requests = Vec::new();
        let mut member_approvals = Vec::new();
        if let ResumeState::Snapshot(snapshot) = &mut state
            && let Some(Slot::Ready(previous)) = self.sessions.get_mut(&id)
        {
            let _ = previous.v2.subagents.adopt(
                std::mem::take(&mut snapshot.session.v2.subagents),
                &snapshot.checked_subagent_branches,
            );
            if previous.projection.branch != snapshot.session.projection.branch {
                previous.accept_readers(&mut pending.held.readers);
                let pre_sync =
                    previous
                        .v2
                        .subagents
                        .resync(replay, &mut markers_sent, &mut reported);
                for sent in pre_sync {
                    previous.send_subagent(&self.cx, &self.outbox, &id, sent)?;
                }
                if replay {
                    previous.v2.delivery.replay_markers = Some(std::mem::take(&mut markers_sent));
                }
                (requests, member_approvals) = self
                    .drain_held(&id, std::mem::take(&mut pending.held))
                    .await?;
                if let Some(Slot::Ready(previous)) = self.sessions.get_mut(&id) {
                    if let Some(markers) = previous.v2.delivery.replay_markers.take() {
                        markers_sent = markers;
                    }
                    previous.v2.subagents.record_reported(&mut reported);
                }
            }
        }
        let mut moved_idle = Vec::new();
        let mut resets = Vec::new();
        let updates = match state {
            ResumeState::Live(config, recovered) => {
                let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) else {
                    return pending.reply.respond_with_error(self.missing(id));
                };
                if let Some((config, cut)) = config {
                    s.config = *config;
                    s.model_through = cut;
                    s.v2.activity.config_through = cut;
                }
                s.v2.activity.reported = false;
                s.v2.reset_turn();
                s.usage_pending = None;
                s.usage_again = false;
                s.title_revision = None;
                s.v2.tools.recover(recovered);
                s.reconcile_v2(Exit::Live)
            }
            ResumeState::Snapshot(Snapshot {
                mut session,
                updates,
                questions,
                ..
            }) => {
                if let Some(Slot::Ready(previous)) = self.sessions.get_mut(&id) {
                    let same_branch = previous.projection.branch == session.projection.branch;
                    if !same_branch {
                        moved_idle = previous.switch_v2();
                        moved_idle.retain(|update| match update {
                            Update::CompactionUpdate(c) => !session
                                .v2
                                .compactions
                                .contains_key(c.compaction_id.0.as_ref()),
                            Update::SessionInfoUpdate(_) if goal.is_some() => false,
                            _ => true,
                        });
                    } else if replay {
                        if previous.received_through() >= session.projection.through {
                            session.v2.activity.resume_live(&mut previous.v2.activity);
                            session.projection.turn = previous.projection.turn.take();
                        }
                        resets.extend(
                            previous
                                .projection
                                .missing_progress(&session.projection)
                                .map(|(request, thought)| {
                                    replacement(request, thought, Vec::new(), None)
                                }),
                        );
                    }
                    previous.v2.submitted.extend(session.v2.submitted.drain());
                    previous.adopt_outcomes(&mut session, replay);
                    previous.adopt(*session, questions);
                    previous.title_revision = None;
                } else {
                    if !replay {
                        session.v2.tools.discard_snapshot_results();
                    }
                    session.v2.adopt_progress(&session.projection);
                    session.v2.bind_view(&session.projection.branch);
                    session.client_has_usage = true;
                    session.usage_scope = self
                        .declarations
                        .usage
                        .then(|| crate::lody::UsageScope::new(true));
                    if let Some(scope) = &mut session.usage_scope {
                        scope.resume(None, &session.projection.branch, session.projection.through);
                    }
                    session.merge_questions(questions);
                    session.config_delivery = ConfigDelivery::Held;
                    self.sessions.insert(id.clone(), Slot::Ready(session));
                }
                updates
            }
        };
        if let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) {
            if replay {
                s.v2.bind_view(&s.projection.branch);
            } else if let Some(notice) = s.v2.view_notice() {
                s.send_update(&self.cx, &self.outbox, &id, notice)?;
            }
            for update in resets.into_iter().chain(moved_idle).chain(updates) {
                s.send_update(&self.cx, &self.outbox, &id, update)?;
            }
            s.accept_readers(&mut pending.held.readers);
            let subagent_sync =
                s.v2.subagents
                    .resync(replay, &mut markers_sent, &mut reported);
            for sent in subagent_sync {
                s.send_subagent(&self.cx, &self.outbox, &id, sent)?;
            }
            if replay {
                s.v2.delivery.replay_markers = Some(markers_sent);
            } else if let Some(map) = &mut s.followers {
                for f in map.values_mut() {
                    f.silent = f.tx.is_none();
                }
            }
        }
        let (more_requests, more_member_approvals) = self.drain_held(&id, pending.held).await?;
        if let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) {
            s.v2.delivery.replay_markers = None;
            for sent in s.v2.subagents.settled(
                &s.projection.branch,
                self.rpc.supports(prompts::subagents::CANCEL),
            ) {
                s.send_subagent(&self.cx, &self.outbox, &id, sent)?;
            }
        }
        requests.extend(more_requests);
        member_approvals.extend(more_member_approvals);
        let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) else {
            return pending.reply.respond_with_error(self.missing(id));
        };
        for update in s.reconcile_v2(if replay { Exit::Replay } else { Exit::Settled }) {
            s.send_update(&self.cx, &self.outbox, &id, update)?;
        }
        let state = match s.interaction_update(&id, &self.interactions, InteractionChange::Resumed)
        {
            Some(update) => Some(update),
            None => s.snapshot(None).filter(|update| {
                !s.v2.activity.reported
                    || !matches!(
                        (s.v2.delivery.shown.last.as_ref(), update),
                        (Some(last), Update::StateUpdate(current))
                            if matches_current_state(last, current)
                    )
            }),
        };
        let commands = crate::commands::v2_commands(&s.config);
        s.v2.available_commands = commands.clone();
        s.v2.directories = pending
            .has_directories
            .then_some(DirectoryNotice::Requested);
        let response = v2::ResumeSessionResponse::new()
            .config_options(s.config_reply_v2())
            .available_commands(commands)
            .meta(crate::lody::model_capabilities_v2(
                &s.config,
                s.agent_id.as_deref(),
                self.declarations.model_capabilities,
            ));
        if let Some(update) = state {
            self.update_v2(&id, update)?;
        }
        if let Some(title) = latest_title {
            self.title(&id, title.title, title.revision, title.source)
                .await?;
        }
        if let Some(read) = goal {
            self.goal_settle(&id, Some(read))?;
        }
        self.clear_suggestion(&id)?;
        pending.reply.respond(response)?;
        self.goal_settle(&id, None)?;
        self.usage(&id);
        self.rate_limits_refresh(&id);
        for request in requests {
            self.spawn(request);
        }
        for ready in member_approvals {
            self.dispatch_member_approval(ready)?;
        }
        self.questions(&id);
        self.drive_prompts_v2(id)
    }

    pub(super) fn fork_v2(&mut self, rpc: Rpc, raw: Value, reply: Responder) -> Result<(), Error> {
        if raw.get("cursorId").is_some_and(|value| !value.is_null()) {
            return reply.respond_with_error(Error::invalid_params());
        }
        let args = match params::<v2::ForkSessionRequest>(raw) {
            Ok(args) => args,
            Err(error) => return reply.respond_with_error(error),
        };
        if self.is_child_session(args.session_id.0.as_ref()) {
            return reply.respond_with_error(if args.system_prompt.is_some() {
                Error::new(-32602, system_prompt::CHILD)
            } else {
                Error::invalid_params()
            });
        }
        let fork_turn =
            match crate::lody::fork_turn_v2(args.meta.as_ref(), self.declarations.fork_at_turn) {
                Ok(turn) => turn,
                Err(error) => return reply.respond_with_error(error),
            };
        let mut ids = HashSet::new();
        if let Err(error) = self.establishment(&rpc, &args.cwd.0, &args.additional_directories) {
            return reply.respond_with_error(error);
        }
        let prompt = match system_prompt::v2(&rpc, args.system_prompt) {
            Ok(prompt) => prompt,
            Err(error) => return reply.respond_with_error(error),
        };
        if !args.config_options.is_empty() && !self.options_supported()
            || args.config_options.iter().any(|item| {
                !ids.insert(&item.config_id)
                    || matches!(item.value, v2::SessionConfigOptionValue::Other(_))
            })
            || !args.mcp_servers.is_empty() && !self.mcp.supported()
        {
            return reply.respond_with_error(Error::invalid_params());
        }
        let servers = match crate::mcp::v2_servers(
            args.mcp_servers,
            prompt.is_some() || !args.additional_directories.is_empty(),
            rpc.supports("mcp.temporary.stdio"),
        ) {
            Ok(servers) => servers,
            Err(error) => return reply.respond_with_error(error),
        };
        if self.sessions.len() + self.resumes.len() + self.creating >= 128 {
            return reply.respond_with_error(busy());
        }
        if fork_turn.is_none()
            && let Some(Slot::Ready(s)) = self.sessions.get(args.session_id.0.as_ref())
        {
            if s.v2.switching.is_some() {
                return reply.respond_with_error(busy());
            }
            if s.v2.viewed().is_none() {
                return reply
                    .respond_with_error(prompts::conversation_changed(args.session_id.0.as_ref()));
            }
        }
        self.creating += 1;
        let admission = self.provider_route_admission.clone();
        let mcp = self.mcp.clone();
        let turn_ids = self.declarations.fork_at_turn;
        let source = args.session_id.to_string();
        let viewed = self.fork_branch(&rpc, &source);
        let path = args.cwd.into_inner();
        let options = args.config_options;
        let roots = v2_roots(args.additional_directories);
        self.spawn_generation(rpc.generation(), async move {
            let mut created_id = None;
            let result = async {
                check_roots(&roots).await?;
                let cwd = canonical(&path).await?;
                #[derive(Serialize)]
                struct Summaries {
                    archived: &'static str,
                }
                let (method, args) = if rpc.supports("session.summaries") {
                    (
                        "session.summaries",
                        encode_native(Summaries {
                            archived: "include",
                        })?,
                    )
                } else {
                    ("session.list", json!({}))
                };
                let listed: Vec<SessionInfo> = rpc.typed(method, args).await?;
                let Some(found) = listed.into_iter().find(|s| s.session_id == source) else {
                    #[cfg(feature = "testing")]
                    crate::lookup_gate::pause(&format!("fork:{source}")).await;
                    return Err(v2::Error::session_not_found(source).into());
                };
                if found.cwd != cwd {
                    return Err(Error::invalid_params());
                }
                let (created, _route_admission) = fork::create(
                    &rpc,
                    found,
                    viewed,
                    fork_turn.as_deref(),
                    None,
                    admission,
                    (prompt, &roots),
                )
                .await?;
                let id = created.session_id;
                created_id = Some(id.clone());
                let attached = attach_session(&rpc, &id, None, None).await?;
                let setup = async {
                    let tree = if rpc.supports("session.branches") {
                        Some(directory(&rpc, &id).await?)
                    } else {
                        None
                    };
                    let branch = default_branch(tree.as_ref(), &attached).to_owned();
                    let mut config = configure(&rpc, &id, &branch, &attached, options).await?;
                    let cut =
                        if rpc.supports("session.model.get") || rpc.supports("session.branches") {
                            refresh_config(&rpc, &id, &branch, &mut config, None).await?
                        } else {
                            let state: TurnRead = step(rpc.typed(
                                "session.turn.get",
                                encode_native(Target {
                                    session_id: &id,
                                    branch_id: &branch,
                                })?,
                            ))
                            .await?;
                            if config.preset.is_some() {
                                config.preset = Some(
                                    step(crate::config::permission(&rpc, &id, &branch))
                                        .await?
                                        .policy
                                        .preset,
                                );
                            }
                            state.through
                        };
                    let tree = if rpc.supports("session.branches") {
                        Some(directory(&rpc, &id).await?)
                    } else {
                        tree
                    };
                    let staged = mcp.stage(&id, servers)?;
                    if let Err(error) = step(staged.ensure(&id)).await {
                        let _ =
                            tokio::time::timeout(Duration::from_secs(5), staged.release(&id)).await;
                        return Err(error);
                    }
                    let mut session = Box::new(Session {
                        grantable: attached.origin.as_deref().is_some_and(|o| o != "internal")
                            && attached.parent_session_id.is_none(),
                        agent_id: attached.agent_id.clone(),
                        model_through: cut,
                        title_revision: Some(0),
                        ..replay_session(&branch, cwd, config, turn_ids, false)
                    });
                    if branch == ROOT_BRANCH_ID {
                        session.projection.through = created.sequence.unwrap_or(attached.sequence);
                    }
                    session.v2.subagents.cancel_supported =
                        rpc.supports(prompts::subagents::CANCEL);
                    session.v2.directories =
                        (!roots.is_empty()).then_some(DirectoryNotice::Requested);
                    session.v2.activity.config_through = cut;
                    if let Some(tree) = &tree {
                        session.v2.default_through = default_through(tree);
                    }
                    Ok(Forked {
                        id: id.clone(),
                        session,
                        mcp: staged,
                        tree,
                    })
                }
                .await;
                if setup.is_err() {
                    let _ = rpc
                        .call(
                            "session.detach",
                            encode_native(SessionId { session_id: &id })?,
                        )
                        .await;
                }
                setup
            }
            .await;
            Work::Forked {
                reply,
                created: created_id,
                result,
            }
        });
        Ok(())
    }

    pub(super) fn finish_fork_v2(
        &mut self,
        reply: Responder,
        created: Option<String>,
        result: Result<Forked, Error>,
    ) -> Result<(), Error> {
        match result {
            Ok(Forked {
                id,
                mut session,
                mcp,
                tree,
            }) => {
                let retired = self.mcp.replace(&id, mcp);
                self.tasks.spawn(retired);
                self.next_preparation += 1;
                session.goal = goal::State::new(self.next_preparation);
                if self.goals() {
                    session.goal.read = Some(GoalRead {
                        branch_id: session.projection.branch.clone(),
                        through: 0,
                        goal: None,
                    });
                }
                if self.declarations.usage {
                    let mut scope = crate::lody::UsageScope::new(true);
                    scope.resume(tree, &session.projection.branch, session.projection.through);
                    session.usage_scope = Some(scope);
                }
                let commands = crate::commands::v2_commands(&session.config);
                session.v2.adopt_progress(&session.projection);
                session.v2.bind_view(&session.projection.branch);
                session.v2.available_commands = commands.clone();
                let meta = crate::lody::model_capabilities_v2(
                    &session.config,
                    session.agent_id.as_deref(),
                    self.declarations.model_capabilities,
                );
                let response = v2::ForkSessionResponse::new(id.clone())
                    .config_options(session.config_reply_v2())
                    .available_commands(commands)
                    .meta(meta);
                self.interrupt_history(&id)?;
                self.sessions.insert(id.clone(), Slot::Ready(session));
                reply.respond(response)?;
                self.reconnect(id.clone(), true);
                if let Some(Slot::Ready(session)) = self.sessions.get_mut(&id)
                    && let Some(switch) = &mut session.v2.switching
                {
                    switch.post_fork = true;
                }
                Ok(())
            }
            Err(mut error) => {
                if let Some(id) = created {
                    if let Some(Value::Object(data)) = &mut error.data {
                        data.insert("sessionId".into(), json!(id));
                    } else {
                        error.data = Some(json!({"sessionId": id}));
                    }
                }
                reply.respond_with_error(error)
            }
        }
    }
}

pub(crate) struct Forked {
    id: String,
    session: Box<Session>,
    mcp: crate::mcp::Bindings,
    tree: Option<BranchDirectory>,
}
