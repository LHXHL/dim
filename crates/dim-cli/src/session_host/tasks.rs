use std::collections::{HashSet, VecDeque};
use std::sync::Arc;

use dim_agent_types::{BranchCreateFailedData, ContextCompactionData, ROOT_BRANCH_ID, ToolUseView};

use super::*;
use crate::model::view::{CompactionDetailState, MemberTarget, TaskKind, ViewRow, WorkflowAction};

const INHERITED_FIRST_WAIT: Duration = Duration::from_secs(1);
pub(super) const INHERITED_TIMEOUT: Duration = Duration::from_secs(5);
const INHERITED_PAGES_PER_READ: usize = 4;

#[derive(Default)]
pub(super) struct BranchHistory {
    pub(super) window: dim_client::window::Window,
    pub done: bool,
    pub consumed: HashSet<String>,
    pub ended: bool,
    pub error: Option<String>,
    live: Vec<Event>,
    pub(super) window_complete: bool,
    cut: bool,
    pub(super) window_error: Option<String>,
    inventory_index: usize,
    inventory_cursor: Option<serde_json::Value>,
    goal_stale: bool,
    earlier: EarlierRead,
    pub running: Option<bool>,
    pub latest_reply: u64,
    pub seen_reply: u64,
}

impl BranchHistory {
    fn restart(&mut self) {
        self.window = Default::default();
        self.done = false;
        self.error = None;
        self.window_complete = false;
        self.cut = false;
        self.window_error = None;
        self.inventory_index = 0;
        self.inventory_cursor = None;
        self.earlier = EarlierRead::None;
    }

    pub(super) fn advance_inventory_through(&mut self, through: u64) {
        self.window.through = Some(through);
        self.inventory_index = 0;
        self.inventory_cursor = None;
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum EarlierRead {
    #[default]
    None,
    Reading,
    Failed,
}

pub(super) struct HistoryRequest {
    pub id: u64,
    session_id: String,
    branch_id: String,
    current: bool,
    stage: ReadStage,
}

pub(super) struct InheritedRequest {
    pub id: u64,
    branch_id: String,
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct InheritedToolKey {
    branch_id: String,
    request_id: String,
    call_id: String,
}

pub(super) struct InheritedTool {
    pub id: u64,
    key: InheritedToolKey,
    pub deadline: Instant,
}

impl InheritedTool {
    fn is(&self, branch: &str, request: &str, call: &str) -> bool {
        self.key.branch_id == branch && self.key.request_id == request && self.key.call_id == call
    }
}

struct InheritedRound {
    deadline: Instant,
    pages_left: usize,
    queried_directory: bool,
}

#[derive(Default)]
pub(super) struct InheritedHistory {
    segments: Vec<InheritedSegment>,
    chain_complete: bool,
    auto_started: bool,
    round: Option<InheritedRound>,
    pub(super) request: Option<InheritedRequest>,
    first_frame_deadline: Option<Instant>,
    first_frame_settled: bool,
    pub(super) tool_request: Option<InheritedTool>,
    tool_queue: VecDeque<InheritedToolKey>,
}

pub(super) struct InheritedSegment {
    branch_id: String,
    window: dim_client::window::Window,
    events: Vec<Event>,
    consumed: HashSet<String>,
    done: bool,
    dirty: bool,
    pub(super) projection: Projection,
    tools: std::collections::HashMap<(String, String), Option<ToolUseView>>,
    compactions: std::collections::HashMap<
        (String, u64),
        (CompactionDetailState, Option<ContextCompactionData>),
    >,
}

impl InheritedHistory {
    pub(super) fn reading(&self) -> bool {
        self.round.is_some()
    }

    pub(super) fn is_at_start(&self) -> bool {
        self.chain_complete && self.segments.iter().all(|segment| segment.done)
    }

    pub(super) fn hold_history(&mut self) -> bool {
        if self.first_frame_settled {
            return false;
        }
        let Some(deadline) = self.first_frame_deadline else {
            return false;
        };
        if Instant::now() < deadline {
            return true;
        }
        self.settle_first_frame();
        false
    }

    pub(super) fn settle_first_frame(&mut self) -> bool {
        if self.first_frame_settled {
            return false;
        }
        self.first_frame_settled = true;
        self.first_frame_deadline = None;
        true
    }

    fn start_round(
        &mut self,
        segments: Vec<dim_client::window::AncestorSegmentSpec>,
        reaches_root: bool,
    ) {
        self.apply_chain(segments, reaches_root);
        self.auto_started = true;
        let now = Instant::now();
        self.round = Some(InheritedRound {
            deadline: now + INHERITED_TIMEOUT,
            pages_left: INHERITED_PAGES_PER_READ,
            queried_directory: false,
        });
        if !self.first_frame_settled && self.first_frame_deadline.is_none() {
            self.first_frame_deadline = Some(now + INHERITED_FIRST_WAIT);
        }
        if self.is_at_start() {
            self.round = None;
            self.settle_first_frame();
        }
    }

    pub(super) fn apply_chain(
        &mut self,
        segments: Vec<dim_client::window::AncestorSegmentSpec>,
        reaches_root: bool,
    ) {
        let keep = self
            .segments
            .iter()
            .zip(&segments)
            .take_while(|(segment, spec)| {
                segment.branch_id == spec.branch_id && segment.cut() == spec.cut
            })
            .count();
        if reaches_root || keep < segments.len() {
            self.segments.truncate(keep);
            self.segments.extend(
                segments
                    .into_iter()
                    .skip(keep)
                    .map(|spec| InheritedSegment::new(spec.branch_id, spec.cut)),
            );
        }
        self.chain_complete = reaches_root;
    }

    fn end_round(&mut self, child: Option<&HashSet<String>>) {
        self.round = None;
        self.settle_first_frame();
        let Some(child) = child else {
            return;
        };
        for index in 0..self.segments.len() {
            if self.segments[index].dirty {
                self.refresh_segment(index, child);
            }
        }
    }

    pub(super) fn segment(&self, branch: &str) -> Option<&InheritedSegment> {
        self.segments
            .iter()
            .find(|segment| segment.branch_id == branch)
    }

    pub(super) fn segment_mut(&mut self, branch: &str) -> Option<&mut InheritedSegment> {
        self.segments
            .iter_mut()
            .find(|segment| segment.branch_id == branch)
    }

    fn next_unread(&self) -> Option<usize> {
        self.segments.iter().position(|segment| !segment.done)
    }

    fn allowed(&self, index: usize, child: &HashSet<String>) -> HashSet<String> {
        let mut allowed = child.clone();
        for segment in &self.segments[..=index] {
            allowed.extend(segment.consumed.iter().cloned());
        }
        allowed
    }

    fn refresh_segment(&mut self, index: usize, child: &HashSet<String>) {
        let allowed = self.allowed(index, child);
        self.segments[index].refresh(&allowed);
    }

    pub(super) fn refresh_all(&mut self, child: &HashSet<String>) {
        for index in 0..self.segments.len() {
            self.refresh_segment(index, child);
        }
    }

    pub(super) fn rows(&self) -> impl DoubleEndedIterator<Item = &Arc<ViewRow>> {
        self.segments
            .iter()
            .rev()
            .flat_map(|segment| segment.projection.rows().iter())
    }
}

impl InheritedSegment {
    fn new(branch_id: String, cut: u64) -> Self {
        Self {
            window: dim_client::window::Window::through(cut),
            branch_id,
            events: Vec::new(),
            consumed: HashSet::new(),
            done: false,
            dirty: false,
            projection: Projection::default(),
            tools: Default::default(),
            compactions: Default::default(),
        }
    }

    fn cut(&self) -> u64 {
        self.window.through.unwrap_or(0)
    }

    fn refresh(&mut self, consumed: &HashSet<String>) {
        let events = std::mem::take(&mut self.events);
        let events = inherited_events(
            dim_client::window::settle_inherited_events(events),
            consumed,
        );
        self.projection = Projection::for_branch(&self.branch_id);
        for event in &events {
            self.projection.replay(&self.branch_id, event);
        }
        for ((request, call), origin) in &self.tools {
            self.projection.tool_lookup(request, call, origin.clone());
        }
        for ((event_id, sequence), (state, data)) in &self.compactions {
            self.projection
                .compaction_detail(event_id, *sequence, state.clone(), data.as_ref());
        }
        if self.done {
            self.projection.whole_history(&self.branch_id);
        } else {
            self.projection.missing_history(&self.branch_id);
        }
        self.projection.tag_inherited(&self.branch_id);
        self.events = events;
        self.dirty = false;
    }

    fn tool_lookup(&mut self, request: &str, call: &str, origin: Option<ToolUseView>) {
        self.tools
            .insert((request.to_owned(), call.to_owned()), origin.clone());
        self.projection.tool_lookup(request, call, origin);
    }

    pub(super) fn set_compaction(
        &mut self,
        event_id: &str,
        sequence: u64,
        state: CompactionDetailState,
        data: Option<&ContextCompactionData>,
    ) -> bool {
        self.compactions.insert(
            (event_id.to_owned(), sequence),
            (state.clone(), data.cloned()),
        );
        self.projection
            .compaction_detail(event_id, sequence, state, data)
    }

    fn unrendered_tool(&self, request_id: &str, call_id: &str) -> bool {
        self.projection.rows().iter().any(|row| {
            row.batch.as_deref() == Some(request_id)
                && row.call_id.as_deref() == Some(call_id)
                && !row.tool_lookup_done
        })
    }
}

fn tool_origin(
    result: Result<serde_json::Value, client::RpcError>,
    branch: &str,
    request: &str,
    call: &str,
) -> (Option<ToolUseView>, Option<String>) {
    let read = result.map_err(|error| error.to_string()).and_then(|value| {
        serde_json::from_value::<dim_agent_types::ToolRead>(value)
            .map_err(|error| error.to_string())
    });
    match read {
        Ok(read)
            if read.branch_id == branch
                && read
                    .call
                    .as_ref()
                    .is_none_or(|known| known.request_id == request && known.call.id == call) =>
        {
            (read.call, None)
        }
        Ok(_) => (None, Some("Tool origin identity changed".to_owned())),
        Err(error) => (None, Some(format!("Tool origin: {error}"))),
    }
}

fn inherited_events(events: Vec<Event>, consumed: &HashSet<String>) -> Vec<Event> {
    let applied: HashSet<String> = events
        .iter()
        .filter_map(|event| match &event.content {
            EventContent::InputApplied(data) => Some(data.input_id.clone()),
            _ => None,
        })
        .collect();
    let mut inherited = Vec::with_capacity(events.len());
    for event in events {
        match &event.content {
            EventContent::Input(data) if data.user.is_some() => {
                if !consumed.contains(&event.id) {
                    continue;
                }
                let synthetic = (!applied.contains(&event.id)).then(|| Event {
                    id: format!("{}-applied", event.id),
                    sequence: event.sequence,
                    create_at: event.create_at,
                    parent_call_id: event.parent_call_id.clone(),
                    content: EventContent::InputApplied(dim_agent_types::InputAppliedData {
                        input_id: event.id.clone(),
                        mode: data.mode,
                    }),
                });
                inherited.push(event);
                if let Some(synthetic) = synthetic {
                    inherited.push(synthetic);
                }
            }
            EventContent::Input(_) => {}
            EventContent::InputApplied(data) if !consumed.contains(&data.input_id) => {}
            EventContent::InputDeleted(data) if !consumed.contains(&data.input_id) => {}
            EventContent::InputWithdraw(data) if !consumed.contains(&data.input_id) => {}
            _ => inherited.push(event),
        }
    }
    inherited
}

enum ReadStage {
    History,
    Cut,
    Inventory(&'static str),
    Goal,
    ToolOrigin { request_id: String, call_id: String },
}

pub(super) struct StopBatch {
    session_id: String,
    projection_id: u64,
    targets: VecDeque<TaskKind>,
    pub request: Option<(u64, String, Option<String>)>,
    attempted: usize,
    errors: usize,
    unavailable: usize,
}

impl HistoryRequest {
    pub(super) fn is_tool_origin(&self, branch: &str, request: &str, call: &str) -> bool {
        self.branch_id == branch
            && matches!(
                &self.stage,
                ReadStage::ToolOrigin { request_id, call_id }
                    if request_id == request && call_id == call
            )
    }
}

impl Worker {
    pub(super) fn invalidate_projection(&mut self) -> String {
        self.opening_reads.clear();
        self.pending_switch = None;
        self.compaction_targets(Default::default());
        self.release_members();
        self.projection_id += 1;
        let mut attached_session = std::mem::take(&mut self.session_id);
        if attached_session.is_empty() {
            attached_session = std::mem::take(&mut self.parked);
        }
        self.projection = Projection::default();
        self.session_cwd = None;
        self.send(Update::Skills(Vec::new()));
        self.session_title = None;
        self.title_revision = 0;
        self.last_usage = None;
        self.context_request = None;
        self.context_stale = false;
        self.cursors.clear();
        self.tool_origins.clear();
        self.default_branch = ROOT_BRANCH_ID.into();
        self.line_configurations.clear();
        self.unreadable_line = None;
        self.focus = DEFAULT_BRANCH_ID.into();
        self.following_default = true;
        self.focus_reset_revision += 1;
        self.permissions_pending = false;
        self.reset_loops();
        self.side = None;
        self.lines.clear();
        self.task_history.clear();
        self.task_history_queue.clear();
        self.directory = None;
        self.directory_request = None;
        self.inherited = None;
        self.workflow.clear();
        if let Some(request) = &mut self.task_history_request {
            request.current = false;
        }
        self.watch_task_output(None);
        self.publish();
        attached_session
    }

    pub(super) fn discover_branch(&mut self, branch_id: &str) {
        if !self.task_history.contains_key(branch_id) {
            self.task_history
                .insert(branch_id.to_owned(), BranchHistory::default());
            self.task_history_queue.push_back(branch_id.to_owned());
            self.changed();
        }
    }

    pub(super) fn line_projection(&mut self, branch_id: &str) -> &mut LineProjection {
        let creation_failed = self.projection.creation_failed(branch_id);
        let history = self
            .task_history
            .get_mut(branch_id)
            .expect("discovered line");
        history.seen_reply = history.latest_reply;
        if !creation_failed
            && ((!self.lines.contains_key(branch_id)
                && (history.window.through.is_some()
                    || history.cut
                    || history.done
                    || history.error.is_some()
                    || self
                        .task_history_request
                        .as_ref()
                        .is_some_and(|request| request.current && request.branch_id == branch_id)))
                || history.window_error.is_some())
        {
            history.restart();
            self.projection.clear_inventory(branch_id);
            if let Some(request) = &mut self.task_history_request
                && request.branch_id == branch_id
            {
                request.current = false;
            }
            if !self.task_history_queue.iter().any(|id| id == branch_id) {
                self.task_history_queue.push_back(branch_id.to_owned());
            }
        }
        let running = self.task_history.get(branch_id).and_then(|at| at.running);
        let line = self
            .lines
            .entry(branch_id.to_owned())
            .or_insert_with(|| LineProjection::new(branch_id));
        if let Some(running) = running {
            line.projection.set_running(running);
        }
        line
    }

    pub(super) fn root_projection(&mut self) {
        self.discover_branch(ROOT_BRANCH_ID);
        let cut_in_flight = self.task_history_request.as_ref().is_some_and(|request| {
            request.current
                && request.branch_id == ROOT_BRANCH_ID
                && matches!(request.stage, ReadStage::Cut | ReadStage::Inventory(_))
        });
        let history_in_flight = self.task_history_request.as_ref().is_some_and(|request| {
            request.current
                && request.branch_id == ROOT_BRANCH_ID
                && matches!(request.stage, ReadStage::History)
        });
        let history = self
            .task_history
            .get_mut(ROOT_BRANCH_ID)
            .expect("discovered root");
        history.seen_reply = history.latest_reply;
        if (!history.window_complete
            && (history.cut || history.done || history.error.is_some() || cut_in_flight))
            || history.window_error.is_some()
        {
            history.restart();
            self.projection.clear_inventory(ROOT_BRANCH_ID);
            self.projection.reset_root_transcript();
            self.cursors.remove(ROOT_BRANCH_ID);
            if let Some(request) = &mut self.task_history_request
                && request.branch_id == ROOT_BRANCH_ID
            {
                request.current = false;
            }
            if !self
                .task_history_queue
                .iter()
                .any(|id| id == ROOT_BRANCH_ID)
            {
                self.task_history_queue.push_back(ROOT_BRANCH_ID.into());
            }
        } else if !history.window_complete
            && !history_in_flight
            && !self
                .task_history_queue
                .iter()
                .any(|id| id == ROOT_BRANCH_ID)
        {
            self.task_history_queue.push_back(ROOT_BRANCH_ID.into());
        }
    }

    pub(super) fn read_lines_from_start(&mut self, lines: &[String]) {
        for line in lines.iter().rev() {
            if self.projection.creation_failed(line) {
                continue;
            }
            self.projection.clear_inventory(line);
            let history = self.task_history.entry(line.clone()).or_default();
            history.restart();
            history.seen_reply = history.latest_reply;
            self.task_history_queue.retain(|queued| queued != line);
            self.task_history_queue.push_front(line.clone());
            if line == ROOT_BRANCH_ID {
                self.projection.reset_root_transcript();
                self.cursors.remove(ROOT_BRANCH_ID);
                if let Some(request) = &mut self.task_history_request
                    && request.branch_id == ROOT_BRANCH_ID
                {
                    request.current = false;
                }
            } else {
                self.lines.remove(line);
                self.line_projection(line);
            }
        }
    }

    pub(super) fn requeue_interrupted_reads(&mut self) {
        if let Some(request) = self.task_history_request.take()
            && request.current
            && request.session_id == self.session_id
        {
            match request.stage {
                ReadStage::ToolOrigin {
                    request_id,
                    call_id,
                } => {
                    let key = (request.branch_id, request_id, call_id);
                    if !self.tool_origins.contains(&key) {
                        self.tool_origins.push_front(key);
                    }
                }
                ReadStage::Goal => {
                    if let Some(history) = self.task_history.get_mut(&request.branch_id) {
                        history.goal_stale = true;
                    }
                }
                ReadStage::History | ReadStage::Cut | ReadStage::Inventory(_) => {
                    if self.task_history.contains_key(&request.branch_id)
                        && !self
                            .task_history_queue
                            .iter()
                            .any(|id| id == &request.branch_id)
                    {
                        self.task_history_queue.push_front(request.branch_id);
                    }
                }
            }
        }
        if let Some(inherited) = &mut self.inherited {
            inherited.request = None;
            if let Some(tool) = inherited.tool_request.take()
                && !inherited.tool_queue.contains(&tool.key)
            {
                inherited.tool_queue.push_front(tool.key);
            }
        }
    }

    pub(super) fn rearm_incomplete_branches(&mut self) {
        let mut restart = Vec::new();
        let mut requeue = Vec::new();
        for (id, history) in &self.task_history {
            if self.projection.creation_failed(id) {
                continue;
            }
            if history.done {
                if history.earlier == EarlierRead::Reading {
                    requeue.push(id.clone());
                }
                continue;
            }
            if history.error.is_some() || history.ended {
                continue;
            }
            let visible = id == &self.focus || self.side.as_deref() == Some(id.as_str());
            if visible {
                requeue.push(id.clone());
            } else {
                restart.push(id.clone());
            }
        }
        restart.sort();
        for id in restart {
            self.projection.clear_inventory(&id);
            if id == ROOT_BRANCH_ID {
                self.projection.reset_root_transcript();
                self.cursors.remove(ROOT_BRANCH_ID);
            } else if let Some(line) = self.lines.get_mut(&id) {
                *line = LineProjection::new(&id);
            }
            if let Some(history) = self.task_history.get_mut(&id) {
                history.restart();
            }
            if !self.task_history_queue.iter().any(|queued| queued == &id) {
                self.task_history_queue.push_back(id);
            }
        }
        requeue.sort();
        for id in requeue {
            if !self.task_history_queue.iter().any(|queued| queued == &id) {
                self.task_history_queue.push_back(id);
            }
        }
    }

    pub(super) fn discover_task_branches(&mut self, event: &Event) {
        match &event.content {
            EventContent::BranchCreate(data) => self.discover_branch(&data.branch),
            EventContent::BranchStart(data) => {
                if let Some(parent) = &data.parent {
                    self.discover_branch(parent);
                }
            }
            EventContent::BranchEnded(data) => {
                self.task_history
                    .entry(data.branch.clone())
                    .and_modify(|history| history.ended = true)
                    .or_insert_with(|| BranchHistory {
                        ended: true,
                        done: true,
                        ..Default::default()
                    });
            }
            EventContent::BranchCreateFailed(data) => {
                let (branch, error) = match data {
                    BranchCreateFailedData::Failed { branch, error, .. } => (branch, error),
                    BranchCreateFailedData::Cancelled { branch, reason, .. } => (branch, reason),
                };
                let history = self.task_history.entry(branch.clone()).or_default();
                let newly_failed = !history.done;
                history.done = true;
                history.error = None;
                history.live.clear();
                history.window_complete = false;
                history.window_error = None;
                self.task_history_queue.retain(|id| id != branch);
                if let Some(request) = &mut self.task_history_request
                    && request.branch_id == *branch
                {
                    request.current = false;
                }
                if newly_failed {
                    let action = if data.retryable() {
                        " via /lines → Enter"
                    } else {
                        ""
                    };
                    self.send(Update::Notice(format!("Branch {branch}: {error}{action}")));
                }
                let first_terminal = !self.projection.creation_failed(branch);
                self.projection.apply(branch, event);
                if self.focus == *branch {
                    let parent = self
                        .projection
                        .line_views()
                        .iter()
                        .find(|line| line.id == *branch)
                        .and_then(|line| line.parent.clone())
                        .filter(|parent| {
                            parent.as_str() == DEFAULT_BRANCH_ID
                                || self.task_history.contains_key(parent)
                        })
                        .unwrap_or_else(|| DEFAULT_BRANCH_ID.into());
                    if parent == ROOT_BRANCH_ID {
                        self.root_projection();
                    } else {
                        self.line_projection(&parent);
                    }
                    self.focus = parent;
                    self.following_default = self.focus == self.default_branch;
                    self.focus_reset_revision += 1;
                    self.reset_loops();
                    self.changed();
                } else if first_terminal {
                    self.changed();
                }
            }
            _ => {}
        }
    }

    pub(super) fn task_event(&mut self, branch_id: &str, event: Event) {
        self.discover_branch(branch_id);
        self.discover_task_branches(&event);
        let shown = branch_id == self.focus || self.side.as_deref() == Some(branch_id);
        let applied = self.cursors.get(branch_id).copied().unwrap_or(0);
        let history = self
            .task_history
            .get_mut(branch_id)
            .expect("discovered branch");
        history.ended |= matches!(event.content, EventContent::BranchEnd(_));
        let mut unread_changed = false;
        if branch_id != self.default_branch
            && event.sequence > applied.max(history.latest_reply)
            && matches!(&event.content, EventContent::Text(data) if !data.delta.trim().is_empty())
        {
            unread_changed = !shown && history.latest_reply == history.seen_reply;
            history.latest_reply = event.sequence;
            if shown {
                history.seen_reply = event.sequence;
            }
        }
        if history.done {
            history.goal_stale |= crate::model::goal::changed(&event.content);
            self.apply(branch_id, event);
        } else {
            history.live.push(event);
            if unread_changed {
                self.changed();
            }
        }
    }

    pub(super) fn retry_task_history(&mut self) {
        for (id, history) in &mut self.task_history {
            if history.error.take().is_some() {
                history.window_error = None;
                if history.earlier == EarlierRead::Failed {
                    history.earlier = EarlierRead::Reading;
                }
                self.task_history_queue.push_back(id.clone());
            }
        }
        self.changed();
    }

    pub(super) fn earlier(&mut self, line: &str, report_start: bool) {
        if self.earlier_member(report_start) {
            return;
        }
        let Some(history) = self.task_history.get(line) else {
            return;
        };
        if line == self.default_branch
            && self.focus == self.default_branch
            && self.default_branch != ROOT_BRANCH_ID
            && history.window.before.is_none()
        {
            self.earlier_inherited(report_start);
            return;
        }
        if !history.done || history.earlier == EarlierRead::Reading {
            return;
        }
        if history.window.before.is_none() {
            if report_start {
                self.send(Update::Notice("Beginning of conversation".into()));
            }
            return;
        }
        let history = self.task_history.get_mut(line).expect("a line's history");
        history.earlier = EarlierRead::Reading;
        history.error = None;
        self.task_history_queue.push_back(line.to_owned());
    }

    pub(super) fn earlier_view(&self) -> Earlier {
        if self.members.selected.is_some() {
            return self.earlier_observation();
        }
        self.task_history
            .get(&self.focus)
            .map_or(Earlier::AtStart, |history| {
                let inherited_reading = self.focus == self.default_branch
                    && self
                        .inherited
                        .as_ref()
                        .is_some_and(InheritedHistory::reading);
                if history.earlier == EarlierRead::Reading || inherited_reading {
                    Earlier::Reading
                } else if history.window.before.is_some()
                    || self.focus == self.default_branch && !self.inherited_at_start()
                {
                    Earlier::Unread
                } else {
                    Earlier::AtStart
                }
            })
    }

    fn inherited_at_start(&self) -> bool {
        self.default_branch == ROOT_BRANCH_ID
            || self
                .inherited
                .as_ref()
                .is_none_or(InheritedHistory::is_at_start)
    }

    pub(super) fn ancestor_chain(
        &self,
    ) -> Option<(Vec<dim_client::window::AncestorSegmentSpec>, bool)> {
        let directory = self.directory.as_ref()?;
        Some(dim_client::window::ancestor_segments(
            directory,
            &self.default_branch,
        ))
    }

    fn child_window_ready(&self) -> bool {
        self.task_history
            .get(&self.default_branch)
            .is_some_and(|history| {
                (history.done || history.window_complete) && history.window.before.is_none()
            })
    }

    fn ensure_inherited(&mut self) -> Option<&mut InheritedHistory> {
        if self.default_branch == ROOT_BRANCH_ID {
            return None;
        }
        Some(self.inherited.get_or_insert_with(InheritedHistory::default))
    }

    fn start_inherited_round(&mut self) {
        let (segments, reaches_root) = self.ancestor_chain().unwrap_or_default();
        if let Some(inherited) = &mut self.inherited {
            inherited.start_round(segments, reaches_root);
        }
        self.changed();
    }

    pub(super) fn begin_inherited(&mut self) {
        if self.session_id.is_empty() || self.focus != self.default_branch {
            return;
        }
        let ready = self.child_window_ready();
        let Some(inherited) = self.ensure_inherited() else {
            return;
        };
        if inherited.auto_started || inherited.reading() || !ready {
            return;
        }
        self.start_inherited_round();
    }

    pub(super) fn reset_inherited(&mut self) {
        let settled = self.focus == self.default_branch && self.child_window_ready();
        self.inherited = (self.default_branch != ROOT_BRANCH_ID).then(InheritedHistory::default);
        if settled && let Some(inherited) = &mut self.inherited {
            inherited.settle_first_frame();
        }
    }

    pub(super) fn register_directory(&mut self, directory: dim_client::wire::BranchDirectory) {
        for entry in &directory.branches {
            self.projection.directory(entry);
            if entry.state == "ended" {
                let history = self
                    .task_history
                    .entry(entry.branch_id.clone())
                    .or_default();
                history.ended = true;
                history.done = true;
            } else {
                self.discover_branch(&entry.branch_id);
            }
        }
        self.directory = Some(directory);
    }

    fn accept_directory(&mut self, directory: dim_client::wire::BranchDirectory) {
        let known = directory
            .branches
            .iter()
            .any(|entry| entry.branch_id == self.default_branch);
        let (segments, reaches_root) =
            dim_client::window::ancestor_segments(&directory, &self.default_branch);
        self.register_directory(directory);
        let mut ended = !known;
        if let Some(inherited) = &mut self.inherited {
            inherited.apply_chain(segments, reaches_root);
            if !known {
                inherited.request = None;
            } else if let Some(round) = &inherited.round
                && (inherited.next_unread().is_none() || round.pages_left == 0)
            {
                ended = true;
            }
        }
        if ended {
            self.end_inherited_round();
        } else {
            self.begin_inherited();
            self.changed();
        }
    }

    pub(super) fn directory_reply(&mut self, result: Result<serde_json::Value, client::RpcError>) {
        if self.directory_request.take().is_none() {
            return;
        }
        match result.map_err(|error| error.to_string()).and_then(|value| {
            serde_json::from_value::<dim_client::wire::BranchDirectory>(value)
                .map_err(|error| error.to_string())
        }) {
            Ok(directory) => self.accept_directory(directory),
            Err(error) => {
                self.end_inherited_round();
                self.send(Update::Notice(format!("Branches: {error}")));
            }
        }
    }

    pub(super) fn enqueue_inherited_tool(&mut self, branch: &str, request: &str, call: &str) {
        let Some(inherited) = &mut self.inherited else {
            return;
        };
        let Some(segment) = inherited.segment(branch) else {
            return;
        };
        let queued = inherited
            .tool_request
            .as_ref()
            .is_some_and(|tool| tool.is(branch, request, call));
        if !segment.unrendered_tool(request, call) || queued {
            return;
        }
        let key = InheritedToolKey {
            branch_id: branch.to_owned(),
            request_id: request.to_owned(),
            call_id: call.to_owned(),
        };
        if !inherited.tool_queue.contains(&key) {
            inherited.tool_queue.push_back(key);
        }
    }

    pub(super) fn set_inherited_tool_lookup(
        &mut self,
        branch: &str,
        request: &str,
        call: &str,
        origin: Option<dim_agent_types::ToolUseView>,
    ) {
        let Some(segment) = self
            .inherited
            .as_mut()
            .and_then(|inherited| inherited.segment_mut(branch))
        else {
            return;
        };
        segment.tool_lookup(request, call, origin);
        self.changed();
    }

    pub(super) fn set_tool_lookup(
        &mut self,
        branch: &str,
        request: &str,
        call: &str,
        origin: Option<dim_agent_types::ToolUseView>,
    ) {
        if let Some(projection) = transcript_mut(&mut self.projection, &mut self.lines, branch) {
            projection.tool_lookup(request, call, origin);
        }
    }

    pub(super) fn tool_origin_needed(&self, branch: &str, request: &str, call: &str) -> bool {
        let projection = if branch == ROOT_BRANCH_ID {
            &self.projection
        } else if let Some(line) = self.lines.get(branch) {
            &line.projection
        } else {
            return false;
        };
        projection.rows().iter().any(|row| {
            row.batch.as_deref() == Some(request)
                && row.call_id.as_deref() == Some(call)
                && !row.tool_lookup_done
        })
    }

    fn earlier_inherited(&mut self, report_start: bool) {
        let ready = self.child_window_ready();
        let inherited = self.ensure_inherited().expect("a non-root default line");
        if inherited.is_at_start() {
            if report_start {
                self.send(Update::Notice("Beginning of conversation".into()));
            }
            return;
        }
        if inherited.reading() || !ready {
            return;
        }
        self.start_inherited_round();
    }

    fn end_inherited_round(&mut self) {
        let child = self
            .task_history
            .get(&self.default_branch)
            .map(|history| &history.consumed);
        if let Some(inherited) = &mut self.inherited {
            inherited.end_round(child);
        }
        self.changed();
    }

    pub(super) fn inherited_deadline(&self) -> Option<Instant> {
        let inherited = self.inherited.as_ref()?;
        let round = inherited.round.as_ref().map(|round| round.deadline);
        let first = (!inherited.first_frame_settled)
            .then_some(inherited.first_frame_deadline)
            .flatten();
        let tool = inherited.tool_request.as_ref().map(|tool| tool.deadline);
        [round, first, tool].into_iter().flatten().min()
    }

    pub(super) fn inherited_timed_out(&mut self) {
        let now = Instant::now();
        let mut changed = false;
        let expired_tool = self
            .inherited
            .as_ref()
            .and_then(|inherited| inherited.tool_request.as_ref())
            .filter(|tool| now >= tool.deadline)
            .map(|tool| tool.key.clone());
        if let Some(key) = expired_tool {
            if let Some(inherited) = &mut self.inherited {
                inherited.tool_request = None;
            }
            self.set_inherited_tool_lookup(&key.branch_id, &key.request_id, &key.call_id, None);
            self.send(Update::Notice("Tool origin: the read timed out".into()));
            changed = true;
        }
        let released = self.inherited.as_mut().is_some_and(|inherited| {
            inherited
                .first_frame_deadline
                .is_some_and(|deadline| now >= deadline)
                && inherited.settle_first_frame()
        });
        changed |= released;
        let expired_round = self
            .inherited
            .as_ref()
            .and_then(|inherited| inherited.round.as_ref())
            .is_some_and(|round| now >= round.deadline);
        if expired_round {
            if let Some(inherited) = &mut self.inherited {
                inherited.request = None;
            }
            self.directory_request = None;
            self.end_inherited_round();
            self.send(Update::Notice("Earlier history: the read timed out".into()));
            changed = true;
        }
        if changed {
            self.changed();
        }
    }

    pub(super) fn inherited_tool_reply(
        &mut self,
        result: Result<serde_json::Value, client::RpcError>,
    ) {
        let Some(tool) = self
            .inherited
            .as_mut()
            .and_then(|inherited| inherited.tool_request.take())
        else {
            return;
        };
        let (origin, notice) = tool_origin(
            result,
            &tool.key.branch_id,
            &tool.key.request_id,
            &tool.key.call_id,
        );
        self.set_inherited_tool_lookup(
            &tool.key.branch_id,
            &tool.key.request_id,
            &tool.key.call_id,
            origin,
        );
        if let Some(notice) = notice {
            self.send(Update::Notice(notice));
        }
    }

    pub(super) fn history_read(&self) -> (bool, dim_client::window::DisplayMode) {
        let display = self
            .client
            .supports(&["session.history.display", "session.history.detail"]);
        let mode =
            dim_client::window::DisplayMode::negotiate(|feature| self.client.offers(feature));
        (display, mode)
    }

    async fn poll_inherited(&mut self) -> crate::Result<()> {
        if self.session_id.is_empty() {
            return Ok(());
        }
        let Some(inherited) = self.inherited.as_ref() else {
            return Ok(());
        };
        let Some(round) = &inherited.round else {
            return Ok(());
        };
        if Instant::now() >= round.deadline {
            self.inherited_timed_out();
            return Ok(());
        }
        if inherited.request.is_some() || self.directory_request.is_some() {
            return Ok(());
        }
        if let Some(index) = inherited.next_unread() {
            if round.pages_left == 0 {
                self.end_inherited_round();
                return Ok(());
            }
            let (display, mode) = self.history_read();
            let branch = inherited.segments[index].branch_id.clone();
            let params = inherited.segments[index].window.params_with_display(
                &self.session_id,
                &branch,
                mode,
            );
            let method = if display {
                "session.history.display"
            } else {
                "session.history"
            };
            return match self.client.send(method, params).await {
                Ok(id) => {
                    if let Some(inherited) = &mut self.inherited {
                        inherited.request = Some(InheritedRequest {
                            id,
                            branch_id: branch,
                        });
                    }
                    Ok(())
                }
                Err(error) if client::is_reconnectable_error(&error) => Err(error),
                Err(error) => {
                    self.end_inherited_round();
                    self.send(Update::Notice(format!("Earlier history: {error}")));
                    Ok(())
                }
            };
        }
        if inherited.chain_complete || round.pages_left == 0 {
            self.end_inherited_round();
            return Ok(());
        }
        if round.queried_directory {
            self.end_inherited_round();
            return Ok(());
        }
        if !self.client.supports(&["session.branches"]) {
            self.end_inherited_round();
            self.send(Update::Notice(
                "Branches: this daemon cannot read the branch directory".into(),
            ));
            return Ok(());
        }
        match self
            .client
            .send("session.branches", json!({"sessionId": self.session_id}))
            .await
        {
            Ok(id) => {
                self.directory_request = Some(id);
                if let Some(round) = self
                    .inherited
                    .as_mut()
                    .and_then(|inherited| inherited.round.as_mut())
                {
                    round.queried_directory = true;
                }
            }
            Err(error) if client::is_reconnectable_error(&error) => return Err(error),
            Err(error) => {
                self.end_inherited_round();
                self.send(Update::Notice(format!("Branches: {error}")));
            }
        }
        Ok(())
    }

    pub(super) fn inherited_reply(
        &mut self,
        result: Result<serde_json::Value, client::RpcError>,
    ) -> crate::Result<()> {
        let Some(request) = self
            .inherited
            .as_mut()
            .and_then(|inherited| inherited.request.take())
        else {
            return Ok(());
        };
        if self
            .inherited
            .as_ref()
            .is_none_or(|inherited| inherited.round.is_none())
        {
            return Ok(());
        }
        if let Err(error) = &result
            && client::is_shutdown_rpc_error(error)
        {
            return Err(Box::new(result.unwrap_err()));
        }
        let index = self.inherited.as_ref().and_then(|inherited| {
            inherited
                .segments
                .iter()
                .position(|segment| segment.branch_id == request.branch_id)
        });
        let Some(index) = index else {
            self.end_inherited_round();
            self.send(Update::Notice("Earlier history line changed".into()));
            return Ok(());
        };
        let (display, mode) = self.history_read();
        let parsed = result.map_err(|error| error.to_string()).and_then(|value| {
            let inherited = self.inherited.as_mut().expect("an inherited read");
            let segment = &mut inherited.segments[index];
            if display {
                let page: dim_client::wire::DisplayPage = serde_json::from_value(value)
                    .map_err(|error| format!("Invalid history reply: {error}"))?;
                segment
                    .window
                    .push_display(page, mode)
                    .map_err(|error| error.to_string())
            } else {
                let page: dim_client::wire::HistoryWindow = serde_json::from_value(value)
                    .map_err(|error| format!("Invalid history reply: {error}"))?;
                segment.window.push(page).map_err(|error| error.to_string())
            }
        });
        let (done, events) = match parsed {
            Ok(_) => {
                let inherited = self.inherited.as_mut().expect("an inherited read");
                let segment = &mut inherited.segments[index];
                (segment.window.before.is_none(), segment.window.take())
            }
            Err(error) => {
                self.end_inherited_round();
                self.send(Update::Notice(format!("Earlier history: {error}")));
                return Ok(());
            }
        };
        let consumed = events.iter().filter_map(|event| match &event.content {
            EventContent::InputConsumed(data) => Some(data.input_id.clone()),
            _ => None,
        });
        let inherited = self.inherited.as_mut().expect("an inherited read");
        let segment = &mut inherited.segments[index];
        segment.consumed.extend(consumed);
        segment.done = done;
        segment.dirty = true;
        segment.events.splice(0..0, events);
        if let Some(round) = &mut inherited.round {
            round.pages_left = round.pages_left.saturating_sub(1);
        }
        let finished = inherited.round.as_ref().is_some_and(|round| {
            round.pages_left == 0 || round.queried_directory && inherited.next_unread().is_none()
        }) || inherited.chain_complete && inherited.next_unread().is_none();
        if finished {
            self.end_inherited_round();
        }
        Ok(())
    }

    async fn poll_inherited_tool(&mut self) {
        if self.session_id.is_empty() {
            return;
        }
        let Some(inherited) = self.inherited.as_mut() else {
            return;
        };
        if inherited.tool_request.is_some() {
            return;
        }
        let Some(key) = inherited.tool_queue.pop_front() else {
            return;
        };
        let needed = inherited
            .segment(&key.branch_id)
            .is_some_and(|segment| segment.unrendered_tool(&key.request_id, &key.call_id));
        if !needed {
            return;
        }
        let params = json!({
            "sessionId": self.session_id,
            "branchId": key.branch_id,
            "requestId": key.request_id,
            "callId": key.call_id,
        });
        match self.client.send("session.tool.get", params).await {
            Ok(id) => {
                if let Some(inherited) = &mut self.inherited {
                    inherited.tool_request = Some(InheritedTool {
                        id,
                        key,
                        deadline: Instant::now() + INHERITED_TIMEOUT,
                    });
                }
            }
            Err(error) => {
                self.set_inherited_tool_lookup(&key.branch_id, &key.request_id, &key.call_id, None);
                self.send(Update::Notice(format!("Tool origin: {error}")));
                self.changed();
            }
        }
    }

    pub(super) async fn poll_task_history(&mut self) -> crate::Result<()> {
        self.poll_inherited().await?;
        self.poll_inherited_tool().await;
        if self.task_history_request.is_some() || self.session_id.is_empty() {
            return Ok(());
        }
        if let Some(branch) = self
            .task_history
            .iter()
            .find_map(|(id, state)| state.goal_stale.then(|| id.clone()))
        {
            self.task_history.get_mut(&branch).unwrap().goal_stale = false;
            if self.methods.contains("session.goal.get") {
                match self
                    .client
                    .send(
                        "session.goal.get",
                        json!({"sessionId":self.session_id,"branchId":branch}),
                    )
                    .await
                {
                    Ok(id) => {
                        self.task_history_request = Some(HistoryRequest {
                            id,
                            session_id: self.session_id.clone(),
                            branch_id: branch,
                            current: true,
                            stage: ReadStage::Goal,
                        })
                    }
                    Err(error) => self.send(Update::Notice(format!("Goal: {error}"))),
                }
                return Ok(());
            }
        }
        while let Some((branch_id, request_id, call_id)) = self.tool_origins.pop_front() {
            if !self.tool_origin_needed(&branch_id, &request_id, &call_id) {
                continue;
            }
            let params = json!({
                "sessionId": self.session_id,
                "branchId": branch_id,
                "requestId": request_id,
                "callId": call_id,
            });
            match self.client.send("session.tool.get", params).await {
                Ok(id) => {
                    self.task_history_request = Some(HistoryRequest {
                        id,
                        session_id: self.session_id.clone(),
                        branch_id,
                        current: true,
                        stage: ReadStage::ToolOrigin {
                            request_id,
                            call_id,
                        },
                    })
                }
                Err(error) => {
                    self.set_tool_lookup(&branch_id, &request_id, &call_id, None);
                    self.send(Update::Notice(format!("Tool origin: {error}")));
                    self.changed();
                }
            }
            return Ok(());
        }
        let Some(branch_id) = self.task_history_queue.pop_front() else {
            return Ok(());
        };
        if !self.client.supports(&["session.history.latestTurn"]) {
            return Err(
                "This daemon cannot read a bounded transcript window; update the daemon".into(),
            );
        }
        let earlier_reading = self.task_history[&branch_id].earlier == EarlierRead::Reading;
        let has_window_or_cut =
            self.task_history[&branch_id].window_complete || self.task_history[&branch_id].cut;
        let window_read = earlier_reading || !has_window_or_cut;
        let needs_transcript = branch_id == self.default_branch
            || branch_id == self.focus
            || self.side.as_deref() == Some(branch_id.as_str())
            || self.lines.contains_key(&branch_id);
        let (stage, method, params) = if !needs_transcript && !has_window_or_cut {
            (
                ReadStage::Cut,
                "session.turn.get",
                json!({"sessionId":self.session_id,"branchId":branch_id}),
            )
        } else if !window_read {
            for required in ["session.input.pending", "session.turn.get"] {
                if !self.task_history[&branch_id].ended && !self.methods.contains(required) {
                    self.fail_inventory(
                        &branch_id,
                        format!("Current-state read unavailable: {required}"),
                    );
                    return Ok(());
                }
            }
            let history = self.task_history.get_mut(&branch_id).unwrap();
            while history.inventory_index < inventory::METHODS.len()
                && (!self
                    .methods
                    .contains(inventory::METHODS[history.inventory_index])
                    || (history.ended
                        && !matches!(
                            inventory::METHODS[history.inventory_index],
                            "session.exec.finished" | "session.collaboration.finished"
                        )))
            {
                history.inventory_index += 1;
            }
            if history.inventory_index == inventory::METHODS.len() {
                self.finish_window(&branch_id);
                return Ok(());
            }
            let method = inventory::METHODS[history.inventory_index];
            let mut params = json!({"sessionId":self.session_id,"branchId":branch_id});
            if method == "session.input.pending" {
                if !self
                    .client
                    .supports(&["session.input.pending.blockPresence"])
                {
                    return Err(
                        "This daemon cannot distinguish user queue inputs; update the daemon"
                            .into(),
                    );
                }
                params["includeBlockPresence"] = json!(true);
            }
            if method != "session.goal.get" {
                params["through"] = json!(history.window.through.unwrap());
            }
            if let Some(after) = &history.inventory_cursor {
                params["after"] = after.clone();
            }
            (ReadStage::Inventory(method), method, params)
        } else {
            (
                ReadStage::History,
                if self
                    .client
                    .supports(&["session.history.display", "session.history.detail"])
                {
                    "session.history.display"
                } else {
                    "session.history"
                },
                self.task_history[&branch_id].window.params_with_display(
                    &self.session_id,
                    &branch_id,
                    dim_client::window::DisplayMode::negotiate(|feature| {
                        self.client.offers(feature)
                    }),
                ),
            )
        };
        match self.client.send(method, params).await {
            Ok(id) => {
                self.task_history_request = Some(HistoryRequest {
                    id,
                    session_id: self.session_id.clone(),
                    branch_id,
                    current: true,
                    stage,
                })
            }
            Err(error) => {
                match stage {
                    ReadStage::History => self.fail_history(&branch_id, error.to_string()),
                    _ => {
                        self.task_history.get_mut(&branch_id).unwrap().error =
                            Some(error.to_string());
                    }
                }
                self.changed();
            }
        }
        Ok(())
    }

    pub(super) async fn task_history_reply(
        &mut self,
        result: Result<serde_json::Value, client::RpcError>,
    ) -> crate::Result<()> {
        let request = self
            .task_history_request
            .take()
            .expect("matched history request");
        if !request.current || request.session_id != self.session_id {
            return Ok(());
        }
        if let Err(error) = &result
            && client::is_shutdown_rpc_error(error)
        {
            self.task_history_request = Some(request);
            return Err(Box::new(result.unwrap_err()));
        }
        if let ReadStage::ToolOrigin {
            request_id,
            call_id,
        } = &request.stage
        {
            let (origin, notice) = tool_origin(result, &request.branch_id, request_id, call_id);
            self.set_tool_lookup(&request.branch_id, request_id, call_id, origin);
            if let Some(notice) = notice {
                self.send(Update::Notice(notice));
            }
            self.changed();
            return Ok(());
        }
        if matches!(request.stage, ReadStage::Goal) {
            let result = result.map_err(|error| error.to_string()).and_then(|value| {
                self.apply_inventory(&request.branch_id, 0, "session.goal.get", value)
                    .map_err(|error| error.to_string())
            });
            if let Err(error) = result {
                self.send(Update::Notice(format!("Goal: {error}")));
            }
            self.changed();
            return Ok(());
        }
        if !matches!(request.stage, ReadStage::History) {
            let result = result.map_err(|error| error.to_string()).and_then(|value| {
                match request.stage {
                    ReadStage::Cut => {
                        let turn: crate::wire::TurnRead =
                            serde_json::from_value(value).map_err(|error| error.to_string())?;
                        if turn.branch_id != request.branch_id {
                            return Err("Inventory branch changed".into());
                        }
                        let history = self.task_history.get_mut(&request.branch_id).unwrap();
                        history.window.through = Some(turn.through);
                        history.cut = true;
                        self.projection.missing_history(&request.branch_id);
                    }
                    ReadStage::Inventory(method) => {
                        let through = self.task_history[&request.branch_id]
                            .window
                            .through
                            .unwrap();
                        let next = self
                            .apply_inventory(&request.branch_id, through, method, value)
                            .map_err(|error| error.to_string())?;
                        let history = self.task_history.get_mut(&request.branch_id).unwrap();
                        if next.is_some() && next == history.inventory_cursor {
                            return Err("Inventory cursor did not advance".into());
                        }
                        if next.is_none() {
                            history.inventory_index += 1;
                        }
                        history.inventory_cursor = next;
                    }
                    ReadStage::History | ReadStage::Goal | ReadStage::ToolOrigin { .. } => {
                        unreachable!()
                    }
                }
                Ok(())
            });
            match result {
                Ok(()) => self.task_history_queue.push_back(request.branch_id),
                Err(error) => self.fail_inventory(&request.branch_id, error),
            }
            self.changed();
            return Ok(());
        }
        let code = result
            .as_ref()
            .err()
            .and_then(|error| error.data.as_ref())
            .and_then(|data| data["appError"].as_str())
            .map(str::to_owned);
        let fatal =
            request.branch_id == self.default_branch && !self.task_history[&request.branch_id].done;
        let (display, mode) = self.history_read();
        let transcript = self.client.offers("session.history.display.transcript");
        let mut at_start = false;
        let needs_ancestors =
            self.default_branch != ROOT_BRANCH_ID && request.branch_id == self.default_branch;
        let result = result.map_err(|error| error.to_string()).and_then(|value| {
            let history = self
                .task_history
                .get_mut(&request.branch_id)
                .expect("current history");
            if display {
                let page: dim_client::wire::DisplayPage = serde_json::from_value(value)
                    .map_err(|error| format!("Invalid history reply: {error}"))?;
                at_start = transcript && page.done();
                if needs_ancestors {
                    history
                        .window
                        .push_display(page, mode)
                        .map_err(|error| error.to_string())
                } else {
                    history
                        .window
                        .push(page.into())
                        .map_err(|error| error.to_string())
                }
            } else {
                let page: dim_client::wire::HistoryWindow = serde_json::from_value(value)
                    .map_err(|error| format!("Invalid history reply: {error}"))?;
                history.window.push(page).map_err(|error| error.to_string())
            }
        });
        let window_ready = matches!(result, Ok(true));
        match result {
            Err(error) => {
                if fatal {
                    return Err(format!("Main branch history: {error}").into());
                }
                self.fail_history(&request.branch_id, error.clone());
                let report = crate::projection::report::Captured::observed(
                    crate::projection::report::Operation::SessionRead,
                    code.as_deref(),
                    format!("Could not read conversation state: {error}"),
                );
                self.reportable(report, true);
            }
            Ok(false) => self.task_history_queue.push_back(request.branch_id.clone()),
            Ok(true) => {
                let history = self
                    .task_history
                    .get_mut(&request.branch_id)
                    .expect("current history");
                history.window_error = None;
                let earlier = history.earlier == EarlierRead::Reading;
                let events = history.window.take_transcript(at_start);
                let mut consumed_changed = false;
                if request.branch_id != ROOT_BRANCH_ID {
                    for event in &events {
                        if let EventContent::InputConsumed(data) = &event.content {
                            consumed_changed |= history.consumed.insert(data.input_id.clone());
                        }
                    }
                }
                let missing_prefix =
                    history.window.dropped_pages() || history.window.before.is_some() && !at_start;
                history.window_complete = true;
                if earlier {
                    history.earlier = EarlierRead::None;
                    let mut older = Projection::for_branch(&request.branch_id);
                    for event in events {
                        self.projection.line_event(&request.branch_id, &event);
                        older.replay(&request.branch_id, &event);
                    }
                    if let Some(projection) =
                        transcript_mut(&mut self.projection, &mut self.lines, &request.branch_id)
                    {
                        projection.prepend(older);
                        self.stream_revision += 1;
                    }
                } else {
                    for event in events {
                        self.replay(&request.branch_id, event);
                    }
                    self.task_history_queue.push_back(request.branch_id.clone());
                }
                if consumed_changed && request.branch_id == self.default_branch {
                    let consumed = self
                        .task_history
                        .get(&self.default_branch)
                        .map(|history| &history.consumed);
                    if let Some(consumed) = consumed
                        && let Some(inherited) = &mut self.inherited
                    {
                        inherited.refresh_all(consumed);
                    }
                }
                self.begin_inherited();
                if missing_prefix {
                    self.projection.missing_history(&request.branch_id);
                    if let Some(line) = self.lines.get_mut(&request.branch_id) {
                        line.projection.missing_history(&request.branch_id);
                    }
                } else {
                    self.projection.whole_history(&request.branch_id);
                    if let Some(line) = self.lines.get_mut(&request.branch_id) {
                        line.projection.whole_history(&request.branch_id);
                    }
                }
            }
        }
        self.changed();
        if window_ready
            && self.model.is_none()
            && request.branch_id == self.default_branch
            && self.default_branch != ROOT_BRANCH_ID
        {
            self.adopt_default_model().await;
        }
        if window_ready {
            self.publish();
        }
        Ok(())
    }

    fn fail_history(&mut self, branch: &str, error: String) {
        let history = self.task_history.get_mut(branch).expect("a line's history");
        history.error = Some(error.clone());
        if history.earlier == EarlierRead::Reading {
            history.earlier = EarlierRead::Failed;
        } else if !history.done && !history.window_complete {
            history.window_error = Some(error);
        }
    }

    fn fail_inventory(&mut self, branch: &str, error: String) {
        let history = self.task_history.get_mut(branch).unwrap();
        history.error = Some(error);
        history.inventory_index = 0;
        history.inventory_cursor = None;
        self.projection.clear_inventory(branch);
        if let Some(line) = self.lines.get_mut(branch) {
            line.projection.clear_inventory(branch);
        }
        self.changed();
    }

    fn finish_window(&mut self, branch: &str) {
        let through = self.task_history[branch]
            .window
            .through
            .expect("loaded window");
        let cursor = self.cursors.get(branch).copied().unwrap_or_default();
        self.cursors.insert(branch.to_owned(), cursor.max(through));
        if let Some(line) = self.lines.get_mut(branch) {
            line.cursor = line.cursor.max(through);
        }
        let history = self.task_history.get_mut(branch).unwrap();
        history.done = true;
        history.error = None;
        let mut live = std::mem::take(&mut history.live);
        let running = history.running;
        live.sort_by_key(|event| event.sequence);
        if let Some(projection) = transcript_mut(&mut self.projection, &mut self.lines, branch)
            && let Some(running) = running
        {
            projection.set_running(running);
        }
        for event in live {
            if event.sequence > through || matches!(event.content, EventContent::Configuration(_)) {
                self.task_event(branch, event);
            }
        }
        self.begin_inherited();
        self.changed();
    }

    pub(super) fn stop_tasks(&mut self, session_id: String, projection_id: u64) {
        if self.task_stops.is_some() {
            self.send(Update::Notice(
                "Stop-all requests are already in progress".into(),
            ));
            return;
        }
        if self.session_id.is_empty()
            || session_id != self.session_id
            || projection_id != self.projection_id
        {
            self.send(Update::Notice(
                "Task attachment changed; reopen the panel before stopping work".into(),
            ));
            return;
        }
        if self.task_history.values().any(|history| !history.done) {
            self.send(Update::Notice(
                "Branch history is incomplete; stop-all unavailable".into(),
            ));
            return;
        }
        if self.workflow_incomplete() {
            self.send(Update::Notice(
                "Workflow inventory is incomplete; stop-all unavailable".into(),
            ));
            return;
        }
        let stop_workflows = self.client.supports(&["workflow.control"]);
        let mut members = HashSet::new();
        let mut targets = VecDeque::new();
        let mut workflows = Vec::new();
        let mut unavailable = 0;
        for task in self
            .projection
            .tasks()
            .iter()
            .filter(|task| task.finished.is_none())
        {
            match &task.kind {
                TaskKind::Command(_) => targets.push_back(task.kind.clone()),
                TaskKind::Member(MemberTarget::Session(id)) if members.insert(id.clone()) => {
                    targets.push_back(task.kind.clone())
                }
                TaskKind::Member(MemberTarget::Session(_)) => {}
                TaskKind::Member(MemberTarget::Starting | MemberTarget::Provider) => {
                    unavailable += 1
                }
                TaskKind::Workflow(view)
                    if stop_workflows && view.run.state.unfinished() && view.pending.is_none() =>
                {
                    workflows.push(task.kind.clone())
                }
                _ => {}
            }
        }
        targets.extend(workflows);
        self.task_stops = Some(StopBatch {
            session_id,
            projection_id,
            targets,
            request: None,
            attempted: 0,
            errors: 0,
            unavailable,
        });
    }

    pub(super) async fn poll_task_stops(&mut self) {
        let Some(batch) = &mut self.task_stops else {
            return;
        };
        if batch.request.is_some() {
            return;
        }
        let Some(target) = batch.targets.pop_front() else {
            let batch = self.task_stops.take().expect("finished stop batch");
            self.report(format!(
                "Stop-all requests for {}: attempted {}, errors {}, unavailable {}.\nStarting members and new work may continue. Profile-supplied member background commands keep running. Teammate Steer messages may wake members. A non-cancelled end of such a command may also wake a member. Unsuppressed reports may wake or steer the leader. The leader may start new work during or after stop-all. Rows wait for real terminal facts.",
                batch.session_id, batch.attempted, batch.errors, batch.unavailable,
            ), batch.errors != 0);
            return;
        };
        let mut workflow = None;
        let (label, method, params) = match target {
            TaskKind::Workflow(view) => {
                let run_id = view.run.run_id;
                workflow = Some(run_id.clone());
                (
                    format!("workflow {run_id}"),
                    "workflow.control",
                    json!({"run_id": run_id, "action": "stop"}),
                )
            }
            TaskKind::Command(target) => (
                format!("command {}/{}", target.branch_id, target.task_id),
                "session.exec.stop",
                json!({
                    "sessionId": batch.session_id, "branchId": target.branch_id, "taskId": target.task_id,
                }),
            ),
            TaskKind::Member(MemberTarget::Session(session_id)) => (
                format!("member {session_id}"),
                "session.stop",
                json!({
                    "sessionId": session_id, "reason": "stopped by the user",
                }),
            ),
            TaskKind::Member(MemberTarget::Starting | MemberTarget::Provider) => {
                unreachable!("admission excludes targets without a member Session")
            }
        };
        batch.attempted += 1;
        let current = batch.projection_id == self.projection_id;
        match self.client.send(method, params).await {
            Ok(id) => {
                if current && let Some(run_id) = &workflow {
                    self.projection
                        .workflow_control_pending(run_id, Some(WorkflowAction::Stop));
                    self.changed();
                }
                self.task_stops.as_mut().expect("stop batch").request = Some((id, label, workflow));
            }
            Err(error) => {
                batch.errors += 1;
                self.send(Update::Notice(format!("Stop-all {label}: {error}")));
                self.changed();
            }
        }
    }

    pub(super) fn task_stop_reply(&mut self, result: Result<serde_json::Value, client::RpcError>) {
        let batch = self.task_stops.as_mut().expect("matched stop reply");
        let (_, target, workflow) = batch.request.take().expect("matched stop target");
        let result = match workflow {
            Some(run_id) if batch.projection_id == self.projection_id => {
                self.workflow_controlled(&run_id, WorkflowAction::Stop, result)
            }
            _ => result.map(drop).map_err(|error| error.to_string()),
        };
        if let Err(error) = result {
            self.task_stops.as_mut().expect("stop batch").errors += 1;
            self.send(Update::Notice(format!("Stop-all {target}: {error}")));
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::client::Message;
    use crate::model::view::{RowKind, ViewSnapshot};

    fn text(sequence: u64, request: &str, delta: &str) -> serde_json::Value {
        json!({
            "id": format!("text-{sequence}"), "sequence": sequence, "create_at": 2000,
            "type": "step", "name": "text",
            "data": {"turn_id": "t2", "request_id": request, "delta": delta}
        })
    }

    fn text_with_id(sequence: u64, id: &str, request: &str, delta: &str) -> serde_json::Value {
        json!({
            "id": id, "sequence": sequence, "create_at": 2000,
            "type": "step", "name": "text",
            "data": {"turn_id": "t2", "request_id": request, "delta": delta}
        })
    }

    fn output_end(sequence: u64, request: &str) -> serde_json::Value {
        json!({
            "sequence": sequence, "create_at": 2000,
            "type": "step", "name": "model-output-end",
            "data": {
                "turn_id": "t2", "request_id": request,
                "status": "completed", "finish_reason": "end_turn"
            }
        })
    }

    fn turn_start(sequence: u64) -> serde_json::Value {
        json!({
            "sequence": sequence, "create_at": 2000,
            "type": "turn", "name": "start",
            "data": {"turn_id": "t2"}
        })
    }

    fn turn_end(sequence: u64) -> serde_json::Value {
        json!({
            "sequence": sequence, "create_at": 2000,
            "type": "turn", "name": "end",
            "data": {"turn_id": "t2", "status": "completed", "reason": "end_turn"}
        })
    }

    fn model_start(sequence: u64, request: &str) -> serde_json::Value {
        json!({
            "sequence": sequence, "create_at": 2000,
            "type": "step", "name": "model-start",
            "data": {"turn_id": "t2", "request_id": request}
        })
    }

    fn tool_use_start(sequence: u64, request: &str, call: &str) -> serde_json::Value {
        json!({
            "sequence": sequence, "create_at": 2000,
            "type": "step", "name": "tool-use-start",
            "data": {"turn_id": "t2", "request_id": request, "call_id": call, "name": "echo"}
        })
    }

    fn event(sequence: u64, request: &str, delta: &str) -> Event {
        serde_json::from_value(text(sequence, request, delta)).expect("a text event")
    }

    fn said(sequence: u64, message: &str) -> serde_json::Value {
        json!({
            "id": format!("in-{sequence}"), "sequence": sequence, "create_at": 2000,
            "type": "input", "name": "message",
            "data": {"user": {"content": [{"type": "text", "text": message}]}}
        })
    }

    fn input_deleted(sequence: u64, input: &str) -> serde_json::Value {
        json!({
            "id": format!("deleted-{sequence}"), "sequence": sequence, "create_at": 2000,
            "type": "input", "name": "deleted", "data": {"input_id": input}
        })
    }

    fn line_created(sequence: u64, branch: &str, at: u64) -> serde_json::Value {
        json!({
            "id": format!("create-{branch}"), "sequence": sequence, "create_at": 2000,
            "type": "branch", "name": "create",
            "data": {
                "branch": branch, "at": {"kind": "sequence", "sequence": at},
                "source": {"kind": "tool", "turn_id": "t1", "request_id": "r1", "call_id": "c1"},
                "prompt": branch,
            }
        })
    }

    fn tell(event: serde_json::Value) -> Event {
        serde_json::from_value(event).expect("a Session event")
    }

    fn listed(worker: &Worker, id: &str) -> crate::model::view::LineView {
        worker
            .projection
            .line_views()
            .iter()
            .find(|line| line.id == id)
            .cloned()
            .unwrap_or_else(|| panic!("line {id} is listed"))
    }

    async fn fail(worker: &mut Worker, what: &str) {
        let id = worker
            .task_history_request
            .as_ref()
            .unwrap_or_else(|| panic!("{what} was sent"))
            .id;
        worker
            .message(Message::Response {
                id,
                result: Err(client::RpcError {
                    code: -32603,
                    message: "the daemon dropped the read".into(),
                    data: None,
                }),
            })
            .await
            .unwrap();
    }

    async fn answer(worker: &mut Worker, page: serde_json::Value) {
        let id = worker
            .task_history_request
            .as_ref()
            .expect("the read in flight")
            .id;
        worker
            .message(Message::Response {
                id,
                result: Ok(page),
            })
            .await
            .unwrap();
    }

    async fn read_earlier_pages(worker: &mut Worker, pages: Vec<serde_json::Value>) {
        worker.task_history_queue.clear();
        worker.earlier(DEFAULT_BRANCH_ID, false);
        for page in pages {
            worker.poll_task_history().await.unwrap();
            answer(worker, page).await;
        }
    }

    fn create_failed(sequence: u64, branch: &str) -> Event {
        serde_json::from_value(create_failed_page(sequence, branch)).expect("a create-failed event")
    }

    fn create_failed_page(sequence: u64, branch: &str) -> serde_json::Value {
        json!({
            "id": format!("create-failed-{sequence}"),
            "sequence": sequence,
            "create_at": 2000,
            "type": "branch",
            "name": "create-failed",
            "data": {
                "status": "failed", "branch": branch,
                "createEvent": sequence - 1, "error": "creation refused"
            }
        })
    }

    async fn hung_up_client() -> Client {
        use std::os::unix::fs::PermissionsExt;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let home = tempfile::tempdir().unwrap();
        let endpoint = home.path().join("daemon.sock");
        let listener = tokio::net::UnixListener::bind(&endpoint).unwrap();
        std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
        let (hung_up, wait) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let _home = home;
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                return;
            }
            let Ok(request) = serde_json::from_str::<serde_json::Value>(&line) else {
                return;
            };
            let mut socket = reader.into_inner();
            let reply = json!({"jsonrpc":"2.0","id":request["id"],"result":{
                "instanceId":"hung-up-test","serverVersion":"test","protocolVersion":4,
                "features":["session.create","session.history","session.history.latestTurn"],
                "daemonProfile":{"kind":"product"}
            }});
            if socket
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .is_err()
            {
                return;
            }
            let _ = socket.shutdown().await;
            drop(socket);
            let _ = hung_up.send(());
        });
        let client = Client::connect(&dim_client::ConnectionConfig {
            endpoint,
            server: dim_client::Server {
                program: std::env::current_exe().unwrap(),
                embedded: false,
            },
            profile: None,
            client_kind: "cli",
            client_name: "dim-cli-test",
            protocol_version: 4,
        })
        .await
        .unwrap();
        wait.await.unwrap();
        client
    }

    #[tokio::test]
    async fn a_failed_earlier_read_returns_the_branch_to_unread_and_reads_again() {
        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        worker.session_id = "s1".into();
        worker.focus = "main".into();
        worker.discover_branch("main");
        let history = worker.task_history.get_mut("main").unwrap();
        history.done = true;
        history.window.before = Some(7);
        history.window.through = Some(9);
        assert_eq!(
            worker.earlier_view(),
            Earlier::Unread,
            "the loaded window has older history"
        );

        worker.earlier("main", false);
        assert_eq!(
            worker.earlier_view(),
            Earlier::Reading,
            "the earlier read is in flight"
        );
        worker.poll_task_history().await.unwrap();
        fail(&mut worker, "the earlier read").await;

        assert_eq!(
            worker.earlier_view(),
            Earlier::Unread,
            "a failed earlier read leaves the older history to read"
        );
        worker.earlier("main", false);
        assert_eq!(
            worker.task_history["main"].earlier,
            EarlierRead::Reading,
            "the next press records another earlier read"
        );
        assert!(
            worker.task_history_queue.contains(&"main".to_owned()),
            "the next press queues a read"
        );
    }

    #[tokio::test]
    async fn a_retried_earlier_read_prepends_the_rows_it_reads() {
        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        worker.session_id = "s1".into();
        worker.discover_branch("b-7c");
        worker
            .command(crate::model::session::Command::FocusLine("b-7c".into()))
            .await
            .unwrap();
        {
            let history = worker.task_history.get_mut("b-7c").unwrap();
            history.done = true;
            history.window.before = Some(200);
            history.window.through = Some(300);
        }
        worker.apply("b-7c", event(300, "r-loaded", "the answer loaded first"));

        worker.earlier("b-7c", false);
        worker.poll_task_history().await.unwrap();
        fail(&mut worker, "the earlier read").await;

        worker
            .command(crate::model::session::Command::TaskHistory {
                projection_id: worker.projection_id,
            })
            .await
            .unwrap();
        worker.poll_task_history().await.unwrap();
        assert!(
            worker.task_history_request.is_some(),
            "the retried read is in flight"
        );
        assert_eq!(
            worker.task_history["b-7c"].window.before,
            Some(200),
            "the retry is the older request the window still holds"
        );
        worker.task_history_queue.clear();
        let older: Vec<_> = (2..=101)
            .map(|sequence| text(sequence, &format!("r-older-{sequence}"), "older "))
            .collect();
        answer(
            &mut worker,
            json!({"events": older, "through": 300, "nextBefore": 2, "nextAfter": 101}),
        )
        .await;

        let rows = worker.lines["b-7c"].projection.rows();
        assert_eq!(rows.len(), 101, "every row of the page joined the line");
        assert_eq!(
            rows[0].text, "older ",
            "the page's first row is ahead of everything loaded"
        );
        assert_eq!(
            rows[100].text, "the answer loaded first",
            "the loaded rows follow the older page"
        );
        assert!(
            !worker.task_history_queue.contains(&"b-7c".to_owned()),
            "the page was an older page, not a first window"
        );
        assert_eq!(
            worker.earlier_view(),
            Earlier::Unread,
            "the window still starts after the event before the page"
        );
        assert_eq!(
            worker.task_history["b-7c"].window.before,
            Some(2),
            "the window holds the older request the page ended at"
        );
    }

    #[tokio::test]
    async fn an_overlapping_earlier_page_starts_the_stream_revision_over() {
        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        worker.session_id = "s1".into();
        worker.discover_branch("b-7c");
        worker
            .command(crate::model::session::Command::FocusLine("b-7c".into()))
            .await
            .unwrap();
        {
            let history = worker.task_history.get_mut("b-7c").unwrap();
            history.done = true;
            history.window.before = Some(200);
            history.window.through = Some(300);
        }
        worker.apply("b-7c", event(300, "r-loaded", "the second half."));
        let revision = worker.stream_revision;

        worker.earlier("b-7c", false);
        worker.poll_task_history().await.unwrap();
        let mut older: Vec<_> = (2..=100)
            .map(|sequence| text(sequence, &format!("r-older-{sequence}"), "older "))
            .collect();
        older.push(text(101, "r-loaded", "the first half, "));
        answer(
            &mut worker,
            json!({"events": older, "through": 300, "nextBefore": 2, "nextAfter": 101}),
        )
        .await;

        assert!(
            worker.stream_revision > revision,
            "the prepend started the stream revision over"
        );
        assert_eq!(
            worker.lines["b-7c"].projection.rows()[99].text,
            "the first half, the second half.",
            "the duplicated row is one row of concatenated text"
        );
    }

    #[tokio::test]
    async fn an_ended_branch_does_not_finish_on_an_earlier_page() {
        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        worker.session_id = "s1".into();
        worker.discover_branch("b-7c");
        worker
            .command(crate::model::session::Command::FocusLine("b-7c".into()))
            .await
            .unwrap();
        {
            let history = worker.task_history.get_mut("b-7c").unwrap();
            history.done = true;
            history.window.before = Some(200);
            history.window.through = Some(300);
        }
        worker.earlier("b-7c", false);
        worker.poll_task_history().await.unwrap();
        {
            let history = worker.task_history.get_mut("b-7c").unwrap();
            history.done = false;
            history.ended = true;
        }
        let older: Vec<_> = (2..=101)
            .map(|sequence| text(sequence, &format!("r-older-{sequence}"), "older "))
            .collect();
        answer(
            &mut worker,
            json!({"events": older, "through": 300, "nextBefore": 2, "nextAfter": 101}),
        )
        .await;

        assert!(
            !worker.task_history["b-7c"].done,
            "an earlier page leaves the ended branch's window unfinished"
        );
        assert_eq!(
            worker.task_history["b-7c"].earlier,
            EarlierRead::None,
            "the earlier page settled the read it answered"
        );
    }

    #[tokio::test]
    async fn a_line_opened_after_a_failed_earlier_read_records_no_read() {
        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        worker.session_id = "s1".into();
        worker.discover_branch("b-7c");
        {
            let history = worker.task_history.get_mut("b-7c").unwrap();
            history.done = true;
            history.window.before = Some(7);
            history.window.through = Some(9);
            history.earlier = EarlierRead::Failed;
        }

        worker
            .command(crate::model::session::Command::FocusLine("b-7c".into()))
            .await
            .unwrap();

        assert_eq!(
            worker.task_history["b-7c"].earlier,
            EarlierRead::None,
            "the line starts over, so nothing earlier is recorded against it"
        );
        assert_eq!(
            worker.earlier_view(),
            Earlier::AtStart,
            "the line's window starts from nothing, so it reports its start"
        );
    }

    #[tokio::test]
    async fn a_tasks_retry_of_an_earlier_read_reports_reading() {
        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        worker.session_id = "s1".into();
        worker.focus = "main".into();
        worker.discover_branch("main");
        {
            let history = worker.task_history.get_mut("main").unwrap();
            history.done = true;
            history.window.before = Some(7);
            history.window.through = Some(9);
        }
        worker.earlier("main", false);
        worker.poll_task_history().await.unwrap();
        fail(&mut worker, "the earlier read").await;

        worker
            .command(crate::model::session::Command::TaskHistory {
                projection_id: worker.projection_id,
            })
            .await
            .unwrap();
        assert_eq!(
            worker.earlier_view(),
            Earlier::Reading,
            "the retried read is the earlier read the window still holds"
        );
        worker.task_history_queue.clear();
        worker.earlier("main", false);
        assert!(
            worker.task_history_queue.is_empty(),
            "a press during the retried read queues nothing"
        );
    }

    #[tokio::test]
    async fn a_failed_window_send_lands_the_line_in_the_error_state() {
        let (mut worker, mut receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        worker.session_id = "s1".into();
        worker.focus = "main".into();
        worker.discover_branch("main");
        worker.client = hung_up_client().await;

        worker.poll_task_history().await.unwrap();

        let history = &worker.task_history["main"];
        assert!(
            history.window_error.is_some(),
            "a window that could not be sent is a failed window: {:?}",
            history.error
        );
        assert!(!history.window_complete, "the window did not read");
        assert!(
            worker.task_history_request.is_none(),
            "no read is in flight"
        );
        assert!(
            !worker.task_history_queue.iter().any(|id| id == "main"),
            "the failed window is not read again on its own"
        );

        worker.publish();
        let snapshot = published(&mut receiver);
        assert!(
            snapshot.window_error.is_some(),
            "the failed window is published, not left loading"
        );
        assert!(!snapshot.history_complete, "the window did not load");
    }

    #[tokio::test]
    async fn a_create_failure_clears_a_failed_window() {
        let (mut worker, mut receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        worker.session_id = "s1".into();
        worker.discover_branch("b-7c");
        worker
            .command(crate::model::session::Command::FocusLine("b-7c".into()))
            .await
            .unwrap();
        worker.poll_task_history().await.unwrap();
        fail(&mut worker, "the line's window").await;
        assert!(worker.task_history["b-7c"].window_error.is_some());

        worker.task_event("b-7c", create_failed(400, "b-7c"));

        let history = &worker.task_history["b-7c"];
        assert!(history.done, "the failed creation settled the line");
        assert!(
            history.error.is_none(),
            "the tasks panel no longer lists it"
        );
        assert!(
            history.window_error.is_none(),
            "the line does not keep the read failure of a window it will never read"
        );
        assert!(
            !history.window_complete,
            "the failed creation read no window"
        );
        worker.publish();
        let snapshot = published(&mut receiver);
        assert!(
            snapshot.window_error.is_none(),
            "the settled line publishes no read failure"
        );
    }

    fn child_states(receiver: &mut std::sync::mpsc::Receiver<Update>) -> Vec<LineState> {
        let mut states = Vec::new();
        while let Ok(update) = receiver.try_recv() {
            if let Update::Snapshot(state) = update
                && let Some(child) = state.lines.iter().find(|line| line.id == "b-7d")
            {
                states.push(child.state.clone());
            }
        }
        states
    }

    fn published(receiver: &mut std::sync::mpsc::Receiver<Update>) -> ViewSnapshot {
        let mut snapshot = None;
        while let Ok(update) = receiver.try_recv() {
            if let Update::Snapshot(state) = update {
                snapshot = Some(*state);
            }
        }
        snapshot.expect("a published snapshot")
    }

    #[tokio::test]
    async fn an_earlier_page_of_a_line_counts_the_lines_it_opened() {
        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        worker.session_id = "s1".into();
        worker.discover_branch("main");
        {
            let history = worker.task_history.get_mut("main").unwrap();
            history.done = true;
            history.window.through = Some(4);
        }
        worker.apply("main", tell(said(2, "find the leak")));
        worker.apply("main", tell(line_created(4, "b-7c", 2)));
        assert_eq!(
            listed(&worker, "b-7c").cut,
            Some(crate::model::view::LineCut {
                sequence: 2,
                messages: 1,
            }),
            "the line b-7c is cut after main's first message"
        );

        worker.task_history_queue.clear();
        worker
            .command(crate::model::session::Command::FocusLine("b-7c".into()))
            .await
            .unwrap();
        worker.task_history_queue.push_back("b-7c".into());
        worker.poll_task_history().await.unwrap();
        answer(
            &mut worker,
            json!({
                "events": [said(10, "carry on"), line_created(12, "b-90", 10)],
                "through": 12, "nextBefore": 10, "nextAfter": 12,
            }),
        )
        .await;
        worker.task_history_queue.clear();
        worker.task_history.get_mut("b-7c").unwrap().done = true;
        assert_eq!(
            listed(&worker, "b-90").cut,
            None,
            "the line's window starts after its start, so the cut counts nothing"
        );

        worker.earlier("b-7c", false);
        assert_eq!(worker.earlier_view(), Earlier::Reading);
        worker.poll_task_history().await.unwrap();
        answer(
            &mut worker,
            json!({
                "events": [said(5, "the first ask")],
                "through": 12, "nextBefore": 1, "nextAfter": 5,
            }),
        )
        .await;
        assert_eq!(
            listed(&worker, "b-90").cut,
            Some(crate::model::view::LineCut {
                sequence: 10,
                messages: 3,
            }),
            "the earlier page reaches the line's start and the cut counts every message"
        );
    }

    fn listed_line(branch: &str, parent: &str, at: u64) -> dim_client::wire::BranchEntry {
        dim_client::wire::BranchEntry {
            purpose: Some(branch.into()),
            cut_messages: None,
            end: None,
            branch_id: branch.into(),
            parent_branch_id: Some(parent.into()),
            branch_point: Some(at),
            state: "open".into(),
            head: 0,
            title: None,
        }
    }

    async fn a_line_discovered_through_its_cut(worker: &mut Worker) {
        worker.session_id = "s1".into();
        worker.discover_branch("main");
        {
            let history = worker.task_history.get_mut("main").unwrap();
            history.done = true;
            history.window.through = Some(4);
        }
        worker.apply("main", tell(said(2, "find the leak")));
        worker.apply("main", tell(line_created(4, "b-7c", 2)));
        worker.projection.directory(&listed_line("b-7c", "main", 2));
        worker
            .projection
            .directory(&listed_line("b-90", "b-7c", 10));

        worker.task_history_queue.clear();
        worker.task_history_queue.push_back("b-7c".into());
        worker.poll_task_history().await.unwrap();
        answer(
            worker,
            json!({"branchId":"b-7c","through":12,"turn":null,"output":null}),
        )
        .await;
        worker.task_history_queue.clear();
        worker.finish_window("b-7c");
        assert_eq!(
            worker.cursors.get("b-7c"),
            Some(&12),
            "the finished cut read left the Session cursor at the line's head"
        );
    }

    async fn open_line(worker: &mut Worker, branch: &str, page: serde_json::Value) {
        worker.task_history_queue.clear();
        worker
            .command(crate::model::session::Command::FocusLine(branch.into()))
            .await
            .unwrap();
        worker.poll_task_history().await.unwrap();
        answer(worker, page).await;
        worker.task_history_queue.clear();
    }

    #[tokio::test]
    async fn opening_a_line_counts_the_history_the_cursor_passed() {
        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        a_line_discovered_through_its_cut(&mut worker).await;
        assert_eq!(
            listed(&worker, "b-90").cut,
            None,
            "the cut read leaves the line's child without a count"
        );

        open_line(
            &mut worker,
            "b-7c",
            json!({
                "events": [
                    said(5, "the first ask"),
                    said(10, "carry on"),
                    line_created(12, "b-90", 10),
                ],
                "through": 12, "nextBefore": 1, "nextAfter": 12,
            }),
        )
        .await;
        assert_eq!(
            listed(&worker, "b-90").cut,
            Some(crate::model::view::LineCut {
                sequence: 10,
                messages: 3,
            }),
            "opening the line counts the child it created before the window"
        );

        worker.task_history.get_mut("b-7c").unwrap().done = true;
        worker.apply("b-7c", tell(said(13, "next ask")));
        worker.apply("b-7c", tell(line_created(15, "b-91", 14)));
        assert_eq!(
            listed(&worker, "b-91").cut,
            Some(crate::model::view::LineCut {
                sequence: 14,
                messages: 4,
            }),
            "the line counts every message it holds when it opens a child"
        );

        for event in [
            said(5, "the first ask"),
            said(10, "carry on"),
            line_created(12, "b-90", 10),
        ] {
            worker.replay("b-7c", tell(event));
        }
        assert_eq!(
            listed(&worker, "b-90").cut,
            Some(crate::model::view::LineCut {
                sequence: 10,
                messages: 3,
            }),
            "the same page again counts nothing twice"
        );
    }

    #[tokio::test]
    async fn a_line_opened_before_its_start_counts_after_the_earlier_page() {
        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        a_line_discovered_through_its_cut(&mut worker).await;
        open_line(
            &mut worker,
            "b-7c",
            json!({
                "events": [said(10, "carry on"), line_created(12, "b-90", 10)],
                "through": 12, "nextBefore": 10, "nextAfter": 12,
            }),
        )
        .await;
        assert_eq!(
            listed(&worker, "b-90").cut,
            None,
            "the window starts after the line's own start, so its cut counts nothing"
        );

        worker.task_history.get_mut("b-7c").unwrap().done = true;
        worker.earlier("b-7c", false);
        assert_eq!(worker.earlier_view(), Earlier::Reading);
        worker.poll_task_history().await.unwrap();
        answer(
            &mut worker,
            json!({
                "events": [said(4, "the first ask")],
                "through": 12, "nextBefore": 1, "nextAfter": 4,
            }),
        )
        .await;
        assert_eq!(
            listed(&worker, "b-90").cut,
            Some(crate::model::view::LineCut {
                sequence: 10,
                messages: 3,
            }),
            "the earlier page reaches the start and counts what the cut inherits"
        );
    }

    #[tokio::test]
    async fn a_line_counts_the_same_whichever_page_arrives_first() {
        let page = || {
            json!({
                "events": [
                    said(4, "the first ask"),
                    said(10, "carry on"),
                    line_created(12, "b-90", 10),
                ],
                "through": 12, "nextBefore": 1, "nextAfter": 12,
            })
        };

        let (mut earlier_first, _receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        a_line_discovered_through_its_cut(&mut earlier_first).await;
        earlier_first
            .projection
            .line_event("b-7c", &tell(said(4, "the first ask")));
        open_line(&mut earlier_first, "b-7c", page()).await;
        assert_eq!(
            listed(&earlier_first, "b-90").cut,
            Some(crate::model::view::LineCut {
                sequence: 10,
                messages: 3,
            }),
            "a page read earlier counts once when the open page repeats it"
        );

        let (mut open_first, _receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        a_line_discovered_through_its_cut(&mut open_first).await;
        open_line(&mut open_first, "b-7c", page()).await;
        open_first
            .projection
            .line_event("b-7c", &tell(said(4, "the first ask")));
        assert_eq!(
            listed(&open_first, "b-90").cut,
            Some(crate::model::view::LineCut {
                sequence: 10,
                messages: 3,
            }),
            "an earlier page that repeats the open page counts nothing twice"
        );
    }

    #[tokio::test]
    async fn a_withdrawal_below_the_cursor_keeps_each_cut_at_its_own_sequence() {
        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        a_line_discovered_through_its_cut(&mut worker).await;
        worker.projection.directory(&listed_line("b-91", "b-7c", 7));
        assert_eq!(listed(&worker, "b-90").cut, None);
        assert_eq!(listed(&worker, "b-91").cut, None);

        open_line(
            &mut worker,
            "b-7c",
            json!({
                "events": [
                    input_deleted(9, "in-5"),
                    text(10, "r1", "carry on"),
                    line_created(12, "b-90", 10),
                ],
                "through": 12, "nextBefore": 9, "nextAfter": 12,
            }),
        )
        .await;
        assert_eq!(
            listed(&worker, "b-90").cut,
            None,
            "the window starts after the line's own start, so its cut counts nothing"
        );

        worker.task_history.get_mut("b-7c").unwrap().done = true;
        worker.earlier("b-7c", false);
        worker.poll_task_history().await.unwrap();
        answer(
            &mut worker,
            json!({
                "events": [said(5, "withdrawn ask"), line_created(8, "b-91", 7)],
                "through": 12, "nextBefore": 1, "nextAfter": 8,
            }),
        )
        .await;
        assert_eq!(
            listed(&worker, "b-91").cut,
            Some(crate::model::view::LineCut {
                sequence: 7,
                messages: 2,
            }),
            "a withdrawal after the cut leaves its message in the count"
        );
        assert_eq!(
            listed(&worker, "b-90").cut,
            Some(crate::model::view::LineCut {
                sequence: 10,
                messages: 1,
            }),
            "a withdrawal before the cut leaves its message out of the count"
        );
    }

    #[tokio::test]
    async fn a_line_read_only_through_its_cut_counts_nothing() {
        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        worker.session_id = "s1".into();
        worker.discover_branch("main");
        {
            let history = worker.task_history.get_mut("main").unwrap();
            history.done = true;
            history.window.through = Some(4);
        }
        worker.apply("main", tell(said(2, "find the leak")));
        worker.apply("main", tell(line_created(4, "b-7c", 2)));

        worker.task_history_queue.clear();
        worker.task_history_queue.push_back("b-7c".into());
        worker.poll_task_history().await.unwrap();
        worker.apply("b-7c", tell(said(10, "carry on")));
        worker.apply("b-7c", tell(line_created(12, "b-90", 10)));
        assert_eq!(
            listed(&worker, "b-90").cut,
            Some(crate::model::view::LineCut {
                sequence: 10,
                messages: 2,
            }),
            "the live events counted the cut before the read settled"
        );

        answer(
            &mut worker,
            json!({"branchId":"b-7c","through":12,"turn":null,"output":null}),
        )
        .await;
        assert_eq!(
            listed(&worker, "b-90").cut,
            None,
            "the line was never read from its start, so its cut counts nothing"
        );
    }

    const TRANSCRIPT_FEATURES: [&str; 7] = [
        "session.create",
        "session.history",
        "session.history.latestTurn",
        "session.input.pending.blockPresence",
        "session.history.display",
        "session.history.detail",
        "session.history.display.transcript",
    ];

    fn transcript_page(
        items: Vec<serde_json::Value>,
        next_before: u64,
        done: bool,
    ) -> serde_json::Value {
        json!({
            "items": items, "through": 1000, "nextBefore": next_before,
            "nextAfter": 1000, "done": done,
        })
    }

    fn thinking_round(first: u64, request: &str) -> Vec<serde_json::Value> {
        let input = format!("in-{first}");
        vec![
            json!({
                "id": input.clone(), "sequence": first, "create_at": 2000,
                "type": "input", "name": "message",
                "data": {"user": {"content": [{"type": "text", "text": "ask"}]}}
            }),
            json!({
                "id": format!("applied-{first}"), "sequence": first + 1, "create_at": 2000,
                "type": "input", "name": "applied", "data": {"input_id": input.clone()}
            }),
            json!({
                "id": format!("consumed-{first}"), "sequence": first + 2, "create_at": 2000,
                "type": "input", "name": "consumed", "data": {"input_id": input}
            }),
            text_with_id(
                first + 3,
                &format!("text-{request}"),
                request,
                "<thinking>x</thinking>answer",
            ),
            output_end(first + 4, request),
            turn_end(first + 5),
        ]
    }

    fn draft_page(first: u64, count: u64) -> Vec<serde_json::Value> {
        (first..first + count)
            .map(|sequence| text(sequence, &format!("r{sequence}"), "draft "))
            .collect()
    }

    fn asked_page(first: u64, count: u64) -> Vec<serde_json::Value> {
        (first..first + count)
            .map(|sequence| said(sequence, &format!("ask {sequence}")))
            .collect()
    }

    async fn a_transcript_read_that_drops_its_oldest_page() -> Worker {
        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&TRANSCRIPT_FEATURES).await;
        worker.session_id = "s1".into();
        worker.discover_branch("main");
        {
            let history = worker.task_history.get_mut("main").unwrap();
            history.done = true;
            history.window.through = Some(4);
        }
        worker.apply("main", tell(said(2, "find the leak")));
        worker.apply("main", tell(line_created(4, "b-7c", 2)));

        let mut head = draft_page(331, 10);
        head.push(line_created(341, "b-90", 240));
        worker.task_history_queue.clear();
        worker
            .command(crate::model::session::Command::FocusLine("b-7c".into()))
            .await
            .unwrap();
        worker.task_history_queue.push_back("b-7c".into());
        worker.poll_task_history().await.unwrap();
        answer(&mut worker, transcript_page(head, 331, false)).await;
        worker.task_history_queue.clear();
        worker.task_history.get_mut("b-7c").unwrap().done = true;

        worker.earlier("b-7c", false);
        for (first, count) in [(321, 10), (301, 20), (271, 30)] {
            worker.poll_task_history().await.unwrap();
            answer(
                &mut worker,
                transcript_page(draft_page(first, count), first, false),
            )
            .await;
        }
        worker.poll_task_history().await.unwrap();
        answer(&mut worker, transcript_page(asked_page(11, 250), 11, true)).await;
        worker
    }

    #[tokio::test]
    async fn a_history_read_that_drops_its_oldest_page_leaves_the_cut_unknown() {
        let worker = a_transcript_read_that_drops_its_oldest_page().await;
        assert_eq!(
            listed(&worker, "b-90").cut,
            None,
            "the retained history misses the dropped page, so the count is unknown"
        );
    }

    #[tokio::test]
    async fn loading_the_page_a_retention_drop_omitted_recounts_the_cut() {
        let mut worker = a_transcript_read_that_drops_its_oldest_page().await;
        assert_eq!(
            worker.earlier_view(),
            Earlier::Unread,
            "the dropped page is the earlier history left to read"
        );
        worker.earlier("b-7c", false);
        worker.poll_task_history().await.unwrap();
        answer(&mut worker, transcript_page(asked_page(11, 250), 11, true)).await;
        assert_eq!(
            listed(&worker, "b-90").cut,
            Some(crate::model::view::LineCut {
                sequence: 240,
                messages: 231,
            }),
            "the page that fills the gap counts what a complete read counts"
        );
    }

    #[tokio::test]
    async fn a_page_with_missing_history_marks_its_snapshot_unread() {
        let (mut worker, receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        worker.session_id = "s1".into();
        worker.focus = DEFAULT_BRANCH_ID.into();
        worker.discover_branch(DEFAULT_BRANCH_ID);
        worker.poll_task_history().await.unwrap();
        answer(
            &mut worker,
            json!({
                "events": [text(2, "r-loaded", "the loaded page")],
                "through": 2, "nextAfter": 2, "nextBefore": 2
            }),
        )
        .await;

        assert!(receiver.try_iter().any(|update| matches!(update, Update::Snapshot(view)
            if view.earlier == Earlier::Unread && view.rows.iter().any(|row| row.text.contains("the loaded page")))));
    }

    #[tokio::test]
    async fn an_earlier_page_keeps_the_unseen_start_of_the_block_it_brings() {
        use crate::model::view::RowKind;

        for (first, second) in [("text-2", "text-3"), ("text-2", "text-2")] {
            let (mut worker, _receiver, _sent) =
                crate::session_host::test_worker(&TRANSCRIPT_FEATURES).await;
            worker.session_id = "s1".into();
            worker.focus = DEFAULT_BRANCH_ID.into();
            worker.discover_branch(DEFAULT_BRANCH_ID);
            worker.poll_task_history().await.unwrap();
            answer(
                &mut worker,
                transcript_page(
                    vec![text_with_id(50, "text-b", "rB", "later answer")],
                    50,
                    false,
                ),
            )
            .await;
            worker.task_history.get_mut(DEFAULT_BRANCH_ID).unwrap().done = true;

            read_earlier_pages(
                &mut worker,
                vec![
                    transcript_page(
                        vec![
                            text_with_id(40, second, "rA", "<thinking>literal</thinking> tail"),
                            output_end(41, "rA"),
                        ],
                        40,
                        false,
                    ),
                    transcript_page(vec![], 39, false),
                    transcript_page(vec![], 38, false),
                    transcript_page(vec![], 37, false),
                ],
            )
            .await;
            let rows = worker.projection.snapshot().rows;
            let literal: Vec<(RowKind, String)> = rows
                .iter()
                .filter(|row| row.text.contains("literal"))
                .map(|row| (row.kind, row.text.clone()))
                .collect();
            assert_eq!(
                literal,
                vec![(
                    RowKind::AssistantMessage,
                    "<thinking>literal</thinking> tail".to_owned()
                )],
                "{first}/{second}: the first forward read keeps the tag literal: {rows:?}"
            );

            read_earlier_pages(
                &mut worker,
                vec![
                    transcript_page(vec![text_with_id(2, first, "rA", "示例：")], 2, false),
                    transcript_page(vec![], 1, true),
                ],
            )
            .await;
            let rows = worker.projection.snapshot().rows;
            let joined: Vec<(RowKind, String, String)> = rows
                .iter()
                .filter(|row| row.text.contains("literal"))
                .map(|row| (row.kind, row.row_id.clone(), row.text.clone()))
                .collect();
            let mut one_pass = crate::projection::Projection::default();
            for event in [
                text_with_id(2, first, "rA", "示例："),
                text_with_id(40, second, "rA", "<thinking>literal</thinking> tail"),
                output_end(41, "rA"),
            ] {
                one_pass.apply(DEFAULT_BRANCH_ID, &tell(event));
            }
            let expected: Vec<(RowKind, String, String)> = one_pass
                .snapshot()
                .rows
                .iter()
                .filter(|row| row.text.contains("literal"))
                .map(|row| (row.kind, row.row_id.clone(), row.text.clone()))
                .collect();
            assert_eq!(
                expected[0].2, "示例：<thinking>literal</thinking> tail",
                "{first}/{second}: the tag is never leading in one pass"
            );
            assert_eq!(
                joined, expected,
                "{first}/{second}: the read that brings the start joins one block: {rows:?}"
            );
            assert!(
                rows.iter().any(|row| row.text == "later answer"),
                "{first}/{second}: the newer request stays: {rows:?}"
            );
        }
    }

    fn rows_of(projection: &crate::projection::Projection) -> Vec<(RowKind, String, String)> {
        projection
            .snapshot()
            .rows
            .iter()
            .map(|row| (row.kind, row.text.clone(), row.row_id.clone()))
            .collect()
    }

    fn whole_rows(branch: &str, events: &[serde_json::Value]) -> Vec<(RowKind, String, String)> {
        let mut whole = crate::projection::Projection::for_branch(branch);
        for event in events {
            whole.apply(branch, &tell(event.clone()));
        }
        whole.whole_history(branch);
        rows_of(&whole)
    }

    fn assert_thoughts_cover_whole(
        partial: &[(RowKind, String, String)],
        whole: &[(RowKind, String, String)],
        label: &str,
    ) {
        let thoughts: Vec<&str> = whole
            .iter()
            .filter(|(kind, ..)| *kind == RowKind::Thinking)
            .map(|(_, text, _)| text.as_str())
            .collect();
        for (kind, text, row_id) in partial {
            if *kind != RowKind::Thinking {
                continue;
            }
            assert!(
                thoughts.contains(&text.as_str()),
                "{label}: Thinking {text:?} (row {row_id}) is not the whole history's thought: partial {partial:?}, whole {whole:?}"
            );
        }
    }

    async fn open_child_page(worker: &mut Worker, page: serde_json::Value) {
        worker.session_id = "s1".into();
        worker.discover_branch("b-7c");
        worker.task_history_queue.clear();
        worker
            .command(crate::model::session::Command::FocusLine("b-7c".into()))
            .await
            .unwrap();
        worker.task_history_queue.clear();
        worker.task_history_queue.push_back("b-7c".into());
        worker.poll_task_history().await.unwrap();
        answer(worker, page).await;
    }

    #[tokio::test]
    async fn a_child_page_that_starts_inside_a_block_keeps_its_tag_literal() {
        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&TRANSCRIPT_FEATURES).await;
        open_child_page(
            &mut worker,
            transcript_page(
                vec![
                    text_with_id(40, "text-2", "rA", "<thinking>literal</thinking> tail"),
                    output_end(41, "rA"),
                ],
                40,
                false,
            ),
        )
        .await;
        let events = [
            text_with_id(2, "text-1", "rA", "示例："),
            text_with_id(40, "text-2", "rA", "<thinking>literal</thinking> tail"),
            output_end(41, "rA"),
        ];
        let partial = rows_of(&worker.lines["b-7c"].projection);
        assert_eq!(
            partial,
            vec![(
                RowKind::AssistantMessage,
                "<thinking>literal</thinking> tail".to_owned(),
                "assistant-text-2".to_owned(),
            )],
            "the child page starts inside the block, so the tag stays literal: {partial:?}"
        );
        assert_thoughts_cover_whole(&partial, &whole_rows("b-7c", &events), "child first page");

        worker.task_history.get_mut("b-7c").unwrap().done = true;
        worker.earlier("b-7c", false);
        worker.poll_task_history().await.unwrap();
        answer(
            &mut worker,
            transcript_page(vec![text_with_id(2, "text-1", "rA", "示例：")], 1, true),
        )
        .await;
        let joined = rows_of(&worker.lines["b-7c"].projection);
        assert_eq!(
            joined,
            whole_rows("b-7c", &events),
            "the page that brings the prefix joins the block as one pass does: {joined:?}"
        );
        assert!(
            joined
                .iter()
                .any(|(kind, text, row_id)| *kind == RowKind::AssistantMessage
                    && text == "示例：<thinking>literal</thinking> tail"
                    && row_id == "assistant-text-1"),
            "the joined row keeps the first event's id: {joined:?}"
        );
    }

    #[tokio::test]
    async fn a_child_page_that_reaches_the_start_groups_its_leading_tag() {
        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&TRANSCRIPT_FEATURES).await;
        let events = [
            text_with_id(40, "text-2", "rA", "<thinking>secret</thinking>answer"),
            output_end(41, "rA"),
        ];
        open_child_page(&mut worker, transcript_page(events.to_vec(), 40, false)).await;
        let partial = rows_of(&worker.lines["b-7c"].projection);
        assert_eq!(
            partial,
            vec![(
                RowKind::AssistantMessage,
                "<thinking>secret</thinking>answer".to_owned(),
                "assistant-text-2".to_owned(),
            )],
            "the page has no start event, so the tag stays literal: {partial:?}"
        );
        assert_thoughts_cover_whole(&partial, &whole_rows("b-7c", &events), "child page");

        worker.task_history.get_mut("b-7c").unwrap().done = true;
        worker.earlier("b-7c", false);
        worker.poll_task_history().await.unwrap();
        answer(&mut worker, transcript_page(vec![], 1, true)).await;
        let rows = rows_of(&worker.lines["b-7c"].projection);
        assert_eq!(
            rows,
            whole_rows("b-7c", &events),
            "the page that reaches the start groups the tag as one pass does: {rows:?}"
        );
        assert!(
            rows.iter()
                .any(|(kind, text, row_id)| *kind == RowKind::Thinking
                    && text == "secret"
                    && row_id == "scan-thought-assistant-text-2"),
            "the thought keeps the scan id: {rows:?}"
        );
    }

    #[tokio::test]
    async fn a_child_cut_does_not_rewrite_the_main_transcript() {
        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&TRANSCRIPT_FEATURES).await;
        worker.session_id = "s1".into();
        worker.discover_branch("main");
        worker.discover_branch("b-7c");
        worker.task_history_queue.clear();
        worker.apply(
            "main",
            tell(text_with_id(
                20,
                "text-main",
                "rMain",
                "<thinking>literal</thinking> tail",
            )),
        );
        worker.apply("main", tell(output_end(21, "rMain")));
        let before = rows_of(&worker.projection);
        assert!(
            before
                .iter()
                .any(|(kind, text, _)| *kind == RowKind::Thinking && text == "literal"),
            "the main row is an unproven block the live fold grouped: {before:?}"
        );

        worker.task_history_queue.push_back("b-7c".into());
        worker.poll_task_history().await.unwrap();
        answer(
            &mut worker,
            json!({"branchId":"b-7c","through":12,"turn":null,"output":null}),
        )
        .await;
        assert_eq!(
            rows_of(&worker.projection),
            before,
            "the child's cut read leaves the main transcript as it was"
        );
    }

    #[tokio::test]
    async fn a_child_cut_counts_the_line_and_keeps_the_main_block_start() {
        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&TRANSCRIPT_FEATURES).await;
        worker.session_id = "s1".into();
        worker.discover_branch("main");
        {
            let history = worker.task_history.get_mut("main").unwrap();
            history.done = true;
            history.window.before = Some(50);
            history.window.through = Some(1000);
        }
        worker.apply("main", tell(said(2, "find the leak")));
        worker.apply("main", tell(line_created(4, "b-7c", 2)));
        worker.apply(
            "main",
            tell(text_with_id(
                20,
                "text-main",
                "rMain",
                "<thinking>literal</thinking> tail",
            )),
        );
        worker.apply("main", tell(output_end(21, "rMain")));

        worker.task_history_queue.clear();
        worker.task_history_queue.push_back("b-7c".into());
        worker.poll_task_history().await.unwrap();
        worker.apply("b-7c", tell(said(10, "carry on")));
        worker.apply("b-7c", tell(line_created(12, "b-90", 10)));
        assert_eq!(
            listed(&worker, "b-90").cut,
            Some(crate::model::view::LineCut {
                sequence: 10,
                messages: 2,
            }),
            "the live events counted the cut before the read settled"
        );
        let before = rows_of(&worker.projection);
        assert!(
            before
                .iter()
                .any(|(kind, text, _)| *kind == RowKind::Thinking && text == "literal"),
            "the main row is an unproven block the live fold grouped: {before:?}"
        );

        answer(
            &mut worker,
            json!({"branchId":"b-7c","through":12,"turn":null,"output":null}),
        )
        .await;
        assert_eq!(
            listed(&worker, "b-90").cut,
            None,
            "a line read only through its cut counts nothing"
        );
        assert_eq!(
            rows_of(&worker.projection),
            before,
            "the metadata-only cut leaves the main text-start marker pending"
        );

        worker.task_history_queue.clear();
        read_earlier_pages(
            &mut worker,
            vec![transcript_page(
                vec![text_with_id(3, "text-3", "rMain", "示例：")],
                1,
                true,
            )],
        )
        .await;
        let joined: Vec<(RowKind, String, String)> = worker
            .projection
            .snapshot()
            .rows
            .iter()
            .filter(|row| row.text.contains("literal"))
            .map(|row| (row.kind, row.text.clone(), row.row_id.clone()))
            .collect();
        let whole: Vec<(RowKind, String, String)> = whole_rows(
            "main",
            &[
                said(2, "find the leak"),
                text_with_id(3, "text-3", "rMain", "示例："),
                line_created(4, "b-7c", 2),
                text_with_id(
                    20,
                    "text-main",
                    "rMain",
                    "<thinking>literal</thinking> tail",
                ),
                output_end(21, "rMain"),
            ],
        )
        .into_iter()
        .filter(|(_, text, _)| text.contains("literal"))
        .collect();
        assert_eq!(
            joined, whole,
            "the root's prefix judges the block by its start, as the whole history does"
        );
        assert_eq!(
            joined[0].2, "assistant-text-3",
            "the joined block keeps its first event's id"
        );
    }

    #[tokio::test]
    async fn a_completed_child_read_does_not_rewrite_the_main_transcript() {
        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&TRANSCRIPT_FEATURES).await;
        worker.session_id = "s1".into();
        worker.discover_branch("main");
        worker.discover_branch("b-7c");
        worker.task_history_queue.clear();
        worker.apply(
            "main",
            tell(text_with_id(
                20,
                "text-main",
                "rMain",
                "<thinking>literal</thinking> tail",
            )),
        );
        worker.apply("main", tell(output_end(21, "rMain")));
        worker.projection.missing_history("main");
        let before = rows_of(&worker.projection);
        assert_eq!(
            before,
            vec![(
                RowKind::AssistantMessage,
                "<thinking>literal</thinking> tail".to_owned(),
                "assistant-text-main".to_owned(),
            )],
            "main's own incomplete declaration settles its row literally"
        );

        worker.task_history_queue.push_back("b-7c".into());
        worker.poll_task_history().await.unwrap();
        answer(
            &mut worker,
            json!({"branchId":"b-7c","through":40,"turn":null,"output":null}),
        )
        .await;
        assert_eq!(
            rows_of(&worker.projection),
            before,
            "the cut read does not touch main's fragments"
        );

        worker.task_history_queue.clear();
        worker
            .command(crate::model::session::Command::FocusLine("b-7c".into()))
            .await
            .unwrap();
        worker.task_history_queue.clear();
        worker.task_history_queue.push_back("b-7c".into());
        worker.poll_task_history().await.unwrap();
        answer(
            &mut worker,
            transcript_page(
                vec![
                    text_with_id(40, "text-2", "rA", "<thinking>literal</thinking> tail"),
                    output_end(41, "rA"),
                ],
                40,
                false,
            ),
        )
        .await;
        assert_eq!(
            rows_of(&worker.projection),
            before,
            "the child's incomplete declaration does not touch main's fragments"
        );

        worker.task_history.get_mut("b-7c").unwrap().done = true;
        worker.earlier("b-7c", false);
        worker.poll_task_history().await.unwrap();
        answer(&mut worker, transcript_page(vec![], 1, true)).await;
        assert_eq!(
            rows_of(&worker.projection),
            before,
            "the child's whole declaration does not rescan main's fragments"
        );
    }

    #[tokio::test]
    async fn a_live_request_after_an_earlier_page_groups_its_tag() {
        use crate::model::view::RowKind;

        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&TRANSCRIPT_FEATURES).await;
        worker.session_id = "s1".into();
        worker.focus = DEFAULT_BRANCH_ID.into();
        worker.discover_branch(DEFAULT_BRANCH_ID);
        worker.poll_task_history().await.unwrap();
        answer(
            &mut worker,
            transcript_page(
                vec![text_with_id(50, "text-w", "rW", "window answer")],
                50,
                false,
            ),
        )
        .await;
        worker.task_history.get_mut(DEFAULT_BRANCH_ID).unwrap().done = true;
        read_earlier_pages(
            &mut worker,
            vec![
                transcript_page(vec![turn_start(40)], 40, false),
                transcript_page(vec![], 39, false),
                transcript_page(vec![], 38, false),
                transcript_page(vec![], 37, false),
            ],
        )
        .await;

        worker.apply(DEFAULT_BRANCH_ID, tell(model_start(60, "rL")));
        worker.apply(
            DEFAULT_BRANCH_ID,
            tell(text_with_id(
                61,
                "text-live",
                "rL",
                "<thinking>secret</thinking>answer",
            )),
        );
        let rows = worker.projection.snapshot().rows;
        let live: Vec<(RowKind, String)> = rows
            .iter()
            .filter(|row| row.text == "secret" || row.text == "answer")
            .map(|row| (row.kind, row.text.clone()))
            .collect();
        assert_eq!(
            live,
            vec![
                (RowKind::Thinking, "secret".to_owned()),
                (RowKind::StreamingAssistant, "answer".to_owned()),
            ],
            "a live request with its model start groups its tag: {rows:?}"
        );

        worker.apply(
            DEFAULT_BRANCH_ID,
            tell(text_with_id(
                62,
                "text-live-2",
                "rM",
                "<thinking>second</thinking>reply",
            )),
        );
        let rows = worker.projection.snapshot().rows;
        let live: Vec<(RowKind, String)> = rows
            .iter()
            .filter(|row| row.text == "second" || row.text == "reply")
            .map(|row| (row.kind, row.text.clone()))
            .collect();
        assert_eq!(
            live,
            vec![
                (RowKind::Thinking, "second".to_owned()),
                (RowKind::StreamingAssistant, "reply".to_owned()),
            ],
            "the loaded turn start groups a request without a model start: {rows:?}"
        );
    }

    #[tokio::test]
    async fn a_page_that_brings_the_tool_use_start_groups_the_block_it_cut() {
        use crate::model::view::RowKind;

        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&TRANSCRIPT_FEATURES).await;
        worker.session_id = "s1".into();
        worker.focus = DEFAULT_BRANCH_ID.into();
        worker.discover_branch(DEFAULT_BRANCH_ID);
        worker.poll_task_history().await.unwrap();
        answer(
            &mut worker,
            transcript_page(
                vec![
                    text_with_id(50, "text-tag", "rA", "<thinking>literal</thinking> tail"),
                    output_end(51, "rA"),
                    text_with_id(52, "text-b", "rB", "later answer"),
                ],
                50,
                false,
            ),
        )
        .await;
        worker.task_history.get_mut(DEFAULT_BRANCH_ID).unwrap().done = true;
        read_earlier_pages(
            &mut worker,
            vec![
                transcript_page(
                    vec![
                        text_with_id(40, "text-head", "rA", "示例："),
                        tool_use_start(41, "rA", "c1"),
                    ],
                    40,
                    false,
                ),
                transcript_page(vec![], 39, false),
                transcript_page(vec![], 38, false),
                transcript_page(vec![], 37, false),
            ],
        )
        .await;
        let rows = worker.projection.snapshot().rows;
        let tagged: Vec<(RowKind, String)> = rows
            .iter()
            .filter(|row| row.text.contains("literal") || row.text.contains(" tail"))
            .map(|row| (row.kind, row.text.clone()))
            .collect();
        assert_eq!(
            tagged,
            vec![
                (RowKind::Thinking, "literal".to_owned()),
                (RowKind::AssistantMessage, " tail".to_owned()),
            ],
            "the tool use start proves the tag block began after it: {rows:?}"
        );
        assert!(
            rows.iter()
                .any(|row| row.kind == RowKind::AssistantMessage && row.text == "示例："),
            "the block the window cut keeps its literal start: {rows:?}"
        );
        assert!(
            rows.iter().any(|row| row.text == "later answer"),
            "the newer request stays: {rows:?}"
        );
    }

    #[tokio::test]
    async fn a_default_transcript_tail_groups_every_round_after_its_end_events() {
        use crate::model::view::RowKind;

        let mut events = Vec::new();
        for round in 1..=9u64 {
            events.extend(thinking_round((round - 1) * 6 + 1, &format!("r{round}")));
        }
        assert_eq!(events.len(), 54);
        let tail = events[22..].to_vec();
        assert_eq!(tail.len(), 32);

        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&TRANSCRIPT_FEATURES).await;
        worker.session_id = "s1".into();
        worker.focus = DEFAULT_BRANCH_ID.into();
        worker.discover_branch(DEFAULT_BRANCH_ID);
        worker.poll_task_history().await.unwrap();
        answer(&mut worker, transcript_page(tail, 23, false)).await;

        let rows = worker.projection.snapshot().rows;
        let grouped: Vec<(RowKind, String)> = rows
            .iter()
            .filter(|row| row.text == "x" || row.text == "answer")
            .map(|row| (row.kind, row.text.clone()))
            .collect();
        let expected: Vec<(RowKind, String)> = (0..5)
            .flat_map(|_| {
                [
                    (RowKind::Thinking, "x".to_owned()),
                    (RowKind::AssistantMessage, "answer".to_owned()),
                ]
            })
            .collect();
        assert_eq!(
            grouped, expected,
            "every whole round after the boundary events groups: {rows:?}"
        );
        assert!(
            rows.iter().all(|row| !row.text.contains("<thinking>")),
            "no round keeps its tag literally: {rows:?}"
        );
    }

    #[tokio::test]
    async fn a_page_that_brings_the_model_start_joins_the_block_whatever_its_ids() {
        use crate::model::view::RowKind;

        for (first, second) in [("text-1", "text-1"), ("text-1", "text-2"), ("", "")] {
            let (mut worker, _receiver, _sent) =
                crate::session_host::test_worker(&TRANSCRIPT_FEATURES).await;
            worker.session_id = "s1".into();
            worker.focus = DEFAULT_BRANCH_ID.into();
            worker.discover_branch(DEFAULT_BRANCH_ID);
            worker.poll_task_history().await.unwrap();
            answer(
                &mut worker,
                transcript_page(
                    vec![
                        text_with_id(50, second, "rA", "king>answer"),
                        output_end(51, "rA"),
                    ],
                    50,
                    false,
                ),
            )
            .await;
            worker.task_history.get_mut(DEFAULT_BRANCH_ID).unwrap().done = true;
            read_earlier_pages(
                &mut worker,
                vec![
                    transcript_page(
                        vec![
                            model_start(40, "rA"),
                            text_with_id(41, first, "rA", "<thinking>x</thin"),
                        ],
                        40,
                        false,
                    ),
                    transcript_page(vec![], 39, false),
                    transcript_page(vec![], 38, false),
                    transcript_page(vec![], 37, false),
                ],
            )
            .await;

            let rows = rows_of(&worker.projection);
            let mut one_pass = crate::projection::Projection::default();
            for event in [
                model_start(40, "rA"),
                text_with_id(41, first, "rA", "<thinking>x</thin"),
                text_with_id(50, second, "rA", "king>answer"),
                output_end(51, "rA"),
            ] {
                one_pass.apply(DEFAULT_BRANCH_ID, &tell(event));
            }
            let row_id = if first.is_empty() {
                "assistant-rA".to_owned()
            } else {
                format!("assistant-{first}")
            };
            let thought_id = format!("scan-thought-{row_id}");
            assert_eq!(
                rows,
                rows_of(&one_pass),
                "{first:?}/{second:?}: the page that brings the start joins one block"
            );
            assert!(
                rows.iter()
                    .any(|(kind, text, id)| *kind == RowKind::Thinking
                        && text == "x"
                        && *id == thought_id),
                "{first:?}/{second:?}: the joined block groups: {rows:?}"
            );
        }

        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&TRANSCRIPT_FEATURES).await;
        worker.session_id = "s1".into();
        worker.focus = DEFAULT_BRANCH_ID.into();
        worker.discover_branch(DEFAULT_BRANCH_ID);
        worker.poll_task_history().await.unwrap();
        answer(
            &mut worker,
            transcript_page(
                vec![
                    text_with_id(50, "text-2", "rA", "king>answer"),
                    output_end(51, "rA"),
                ],
                50,
                false,
            ),
        )
        .await;
        worker.task_history.get_mut(DEFAULT_BRANCH_ID).unwrap().done = true;
        read_earlier_pages(
            &mut worker,
            vec![
                transcript_page(
                    vec![text_with_id(41, "text-1", "rA", "<thinking>x</thin")],
                    40,
                    false,
                ),
                transcript_page(vec![], 39, false),
                transcript_page(vec![], 38, false),
                transcript_page(vec![], 37, false),
            ],
        )
        .await;
        assert_eq!(
            rows_of(&worker.projection),
            vec![(
                RowKind::AssistantMessage,
                "<thinking>x</thinking>answer".to_owned(),
                "assistant-text-1".to_owned(),
            )],
            "without the start the joined bytes stay literal"
        );
    }

    #[tokio::test]
    async fn a_create_failure_returns_to_the_parent_the_directory_knows() {
        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        worker.session_id = "s1".into();
        worker.focus = "main".into();
        worker.discover_branch("b-7c");
        {
            let history = worker.task_history.get_mut("b-7c").unwrap();
            history.done = true;
            history.window_complete = true;
            history.window.through = Some(2);
        }
        worker.task_history_queue.clear();
        let create: Event = serde_json::from_value(json!({
            "id": "create-child", "sequence": 2, "create_at": 1000, "type": "branch", "name": "create",
            "data": {
                "at": {"kind": "sequence", "sequence": 1}, "branch": "b-7d", "prompt": "Narrow the parser",
                "source": {"kind": "host", "operation_id": "op"}
            }
        }))
        .expect("a branch create event");
        worker.apply("b-7c", create);
        worker
            .command(Command::FocusLine("b-7d".into()))
            .await
            .unwrap();
        worker.poll_task_history().await.unwrap();
        assert_eq!(
            worker
                .task_history_request
                .as_ref()
                .map(|read| read.branch_id.as_str()),
            Some("b-7d"),
            "the child's first window is in flight"
        );

        worker.task_event("b-7c", create_failed(400, "b-7d"));
        assert_eq!(
            worker.focus, "b-7c",
            "the failed line returns to the line it was cut from"
        );
        assert!(
            worker.task_history["b-7d"].done,
            "the failed line is terminal"
        );
        assert!(
            worker.task_history_queue.contains(&"b-7c".to_owned())
                && !worker.task_history_queue.contains(&"b-7d".to_owned()),
            "the parent is read again; the failed line is not"
        );
        worker
            .command(Command::FocusLine("b-7d".into()))
            .await
            .unwrap();
        assert_eq!(
            worker.focus, "b-7c",
            "the failed line is refused while the parent's window reads"
        );

        fail(&mut worker, "the failed line's first window").await;
        worker.poll_task_history().await.unwrap();
        assert_eq!(
            worker
                .task_history_request
                .as_ref()
                .map(|read| read.branch_id.as_str()),
            Some("b-7c"),
            "the parent's window reads again"
        );
        fail(&mut worker, "the parent's window").await;
        worker.poll_task_history().await.unwrap();
        assert!(
            worker.task_history["b-7c"].window_error.is_some(),
            "the parent's window failed"
        );
        worker
            .command(Command::FocusLine("b-7d".into()))
            .await
            .unwrap();
        assert_eq!(
            worker.focus, "b-7c",
            "the failed line is refused after the parent's window fails"
        );
    }

    #[tokio::test]
    async fn a_create_failure_is_terminal_whatever_the_page_order() {
        let create = json!({
            "id": "create-child", "sequence": 2, "create_at": 1000, "type": "branch", "name": "create",
            "data": {
                "at": {"kind": "sequence", "sequence": 1}, "branch": "b-7d", "prompt": "Narrow the parser",
                "source": {"kind": "host", "operation_id": "op"}
            }
        });
        let mut interrupted = create_failed_page(3, "b-7d");
        interrupted["data"]["error"] = dim_agent_types::BRANCH_CREATE_RESTARTED.into();
        let cancelled = |reason: &str| {
            let mut event = create_failed_page(3, "b-7d");
            event["data"] = json!({"status": "cancelled", "branch": "b-7d", "createEvent": 2, "reason": reason});
            event
        };
        for (live, page, expected) in [
            (
                false,
                vec![create.clone(), cancelled("branch creation cancelled")],
                LineState::CreationFailed,
            ),
            (
                false,
                vec![
                    create.clone(),
                    cancelled(dim_agent_types::BRANCH_CREATE_SESSION_CLOSED),
                ],
                LineState::CreationInterrupted,
            ),
            (true, vec![create.clone()], LineState::CreationFailed),
            (
                false,
                vec![create.clone(), create_failed_page(3, "b-7d")],
                LineState::CreationFailed,
            ),
            (
                false,
                vec![create, interrupted],
                LineState::CreationInterrupted,
            ),
        ] {
            let (mut worker, mut receiver, _sent) =
                crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
            worker.session_id = "s1".into();
            worker.focus = "main".into();
            worker.discover_branch("b-7c");
            worker
                .command(Command::FocusLine("b-7c".into()))
                .await
                .unwrap();
            worker.poll_task_history().await.unwrap();
            if live {
                worker.task_event("b-7c", create_failed(400, "b-7d"));
                assert!(
                    !worker
                        .projection
                        .line_views()
                        .iter()
                        .any(|line| line.id == "b-7d"),
                    "{page:?}: the page has not projected the child"
                );
                worker
                    .command(Command::FocusLine("b-7d".into()))
                    .await
                    .unwrap();
                assert_eq!(
                    worker.focus, "b-7c",
                    "{page:?}: the unprojected child is refused"
                );
            }
            answer(
                &mut worker,
                json!({"events": page, "through": 300, "nextBefore": 1, "nextAfter": 300}),
            )
            .await;
            assert_eq!(
                child_states(&mut receiver),
                std::slice::from_ref(&expected),
                "{page:?}: the first snapshot publishing the child is terminal"
            );
            assert!(
                !worker.task_history_queue.contains(&"b-7d".to_owned()),
                "{page:?}: the page queued the failed child"
            );
            worker.methods.insert("session.input.pending".into());
            worker.methods.insert("session.turn.get".into());
            worker.poll_task_history().await.unwrap();
            assert!(
                matches!(
                    worker.task_history_request.as_ref(),
                    Some(read) if read.branch_id == "b-7c"
                        && matches!(read.stage, ReadStage::Inventory("session.input.pending"))
                ),
                "{page:?}: the parent's inventory is still pending"
            );
            worker
                .command(Command::FocusLine("b-7d".into()))
                .await
                .unwrap();
            assert_eq!(
                worker.focus, "b-7c",
                "{page:?}: the child is refused while the parent inventory is pending"
            );
            assert!(
                !worker.lines.contains_key("b-7d"),
                "{page:?}: the refused child has no transcript"
            );
            answer(
                &mut worker,
                json!({"branchId":"b-7c","through":300,"inputs":[],"next":null}),
            )
            .await;
            worker.poll_task_history().await.unwrap();
            answer(
                &mut worker,
                json!({"branchId":"b-7c","through":300,"turn":null,"output":null}),
            )
            .await;
            worker.poll_task_history().await.unwrap();

            let child = worker
                .projection
                .line_views()
                .iter()
                .find(|line| line.id == "b-7d")
                .expect("the page projected the child");
            assert_eq!(child.state, expected, "{page:?}: the child is terminal");
            assert!(
                worker.task_history["b-7d"].done,
                "{page:?}: the parent's finished window did not reset the child"
            );
            assert!(
                !worker.task_history_queue.contains(&"b-7d".to_owned()),
                "{page:?}: the parent's window did not queue the child"
            );
            worker
                .command(Command::FocusLine("b-7d".into()))
                .await
                .unwrap();
            assert_eq!(worker.focus, "b-7c", "{page:?}: the child stays refused");
            assert!(
                !worker.lines.contains_key("b-7d"),
                "{page:?}: the refused child has no transcript"
            );
            if live {
                worker.line_projection("b-7d");
                assert!(
                    worker.task_history["b-7d"].done,
                    "{page:?}: opening the failed line keeps it terminal"
                );
                assert!(
                    !worker.task_history_queue.contains(&"b-7d".to_owned()),
                    "{page:?}: the failed line is not read again on its own"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_live_create_failure_publishes_the_terminal_directory_without_focus() {
        let (mut worker, mut receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        worker.session_id = "s1".into();
        worker.focus = "main".into();
        worker.discover_branch("b-7c");
        worker
            .command(Command::FocusLine("b-7c".into()))
            .await
            .unwrap();
        worker.poll_task_history().await.unwrap();
        answer(
            &mut worker,
            json!({"events":[{
                "id": "create-child", "sequence": 2, "create_at": 1000, "type": "branch", "name": "create",
                "data": {
                    "at": {"kind": "sequence", "sequence": 1}, "branch": "b-7d", "prompt": "Narrow the parser",
                    "source": {"kind": "host", "operation_id": "op"}
                }
            }], "through": 300, "nextBefore": 1, "nextAfter": 300}),
        )
        .await;
        let snapshot = published(&mut receiver);
        let child = snapshot
            .lines
            .iter()
            .find(|line| line.id == "b-7d")
            .expect("the parent's first page published the child");
        assert_eq!(
            child.state,
            LineState::Waiting,
            "the child waits for its creation"
        );

        worker.methods.insert("session.input.pending".into());
        worker.methods.insert("session.turn.get".into());
        worker.task_history_queue.clear();
        worker.task_history_queue.push_back("b-7c".into());
        worker.poll_task_history().await.unwrap();
        assert!(
            matches!(
                worker.task_history_request.as_ref().map(|read| &read.stage),
                Some(ReadStage::Inventory("session.input.pending"))
            ),
            "the parent's inventory is in flight"
        );
        fail(&mut worker, "the parent's inventory").await;
        assert!(
            worker.task_history["b-7c"].error.is_some(),
            "the parent's inventory failed"
        );
        worker.publish();
        let snapshot = published(&mut receiver);
        let child = snapshot
            .lines
            .iter()
            .find(|line| line.id == "b-7d")
            .expect("the failed inventory leaves the child listed");
        assert_eq!(
            child.state,
            LineState::Waiting,
            "the failed inventory left the child waiting"
        );

        worker.task_event("b-7c", create_failed(400, "b-7d"));
        assert!(
            worker.publish_at.is_some(),
            "the terminal directory state schedules a snapshot without focus"
        );
        worker.publish();
        let snapshot = published(&mut receiver);
        let child = snapshot
            .lines
            .iter()
            .find(|line| line.id == "b-7d")
            .expect("the published directory keeps the child");
        assert_eq!(
            child.state,
            LineState::CreationFailed,
            "the published snapshot shows the terminal state, not waiting"
        );
        assert_eq!(snapshot.focus, "b-7c", "the parent stays shown");

        worker.task_event("b-7c", create_failed(401, "b-7d"));
        assert!(
            worker.publish_at.is_none(),
            "a repeated failure schedules no second snapshot"
        );
    }

    fn line_ended(sequence: u64, branch: &str, end_event: u64) -> serde_json::Value {
        json!({
            "id": format!("ended-{branch}"),
            "sequence": sequence,
            "create_at": 2000,
            "type": "branch",
            "name": "ended",
            "data": {
                "branch": branch,
                "endEvent": end_event,
                "source": {"kind": "host", "operation_id": "session.fork"}
            }
        })
    }

    #[tokio::test]
    async fn a_replayed_creation_follows_the_directory_the_attach_read() {
        let (mut fork, _receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        fork.session_id = "f1".into();
        fork.discover_branch("main");
        {
            let history = fork.task_history.get_mut("main").unwrap();
            history.done = true;
            history.window.through = Some(6);
        }
        let mut tombstone = listed_line("b-c1", "main", 2);
        tombstone.state = "ended".into();
        fork.projection.directory(&tombstone);
        {
            let history = fork.task_history.entry("b-c1".to_owned()).or_default();
            history.ended = true;
            history.done = true;
        }
        fork.task_history_queue.clear();
        fork.replay("main", tell(line_created(4, "b-c1", 2)));
        assert_eq!(
            listed(&fork, "b-c1").state,
            LineState::Ended,
            "the directory's ended row survives the copied creation"
        );
        assert!(
            !fork.task_history_queue.contains(&"b-c1".to_owned()),
            "the fork lists the line as ended, so the replay reads no turn"
        );
        fork.replay("main", tell(line_ended(5, "b-c1", 1)));
        assert_eq!(
            listed(&fork, "b-c1").state,
            LineState::EndedByOperation,
            "the fork's own end names its operation"
        );
        assert!(
            !fork.task_history_queue.contains(&"b-c1".to_owned()),
            "the end queues no read either"
        );
        fork.replay("main", create_failed(6, "b-cf"));
        fork.replay("main", tell(line_created(7, "b-cf", 2)));
        assert_eq!(
            listed(&fork, "b-cf").state,
            LineState::CreationFailed,
            "a failed creation still shows its terminal row"
        );

        let (mut source, _receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        source.session_id = "s1".into();
        source.discover_branch("main");
        {
            let history = source.task_history.get_mut("main").unwrap();
            history.done = true;
            history.window.through = Some(6);
        }
        source.projection.directory(&listed_line("b-c1", "main", 2));
        source.discover_branch("b-c1");
        assert!(
            source.task_history_queue.contains(&"b-c1".to_owned()),
            "the source lists the line, so its read starts"
        );
        source.task_history_queue.clear();
        source.replay("main", tell(line_created(4, "b-c1", 2)));
        assert_eq!(
            listed(&source, "b-c1").state,
            LineState::Waiting,
            "the source's line is still open"
        );
    }

    #[tokio::test]
    async fn entries_mode_negotiates_on_all_five_features_and_falls_back_to_transcript() {
        const ENTRIES_FEATURES: [&str; 9] = [
            "session.create",
            "session.history",
            "session.history.latestTurn",
            "session.input.pending.blockPresence",
            "session.history.display",
            "session.history.detail",
            "session.history.display.tail",
            "session.history.display.transcript",
            "session.history.display.entries",
        ];
        async fn wait_sent(
            sent: &std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
            index: usize,
        ) -> serde_json::Value {
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
            loop {
                if let Some(value) = sent.lock().unwrap().get(index).cloned() {
                    return value;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "timed out waiting for sent request #{index}"
                );
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        }

        let (mut worker, _receiver, sent) =
            crate::session_host::test_worker(&ENTRIES_FEATURES).await;
        worker.session_id = "s1".into();
        worker.discover_branch("main");
        worker.poll_task_history().await.unwrap();
        let initial = wait_sent(&sent, 0).await;
        assert_eq!(initial["method"], "session.history.display");
        assert_eq!(initial["params"]["tail"], true);
        assert_eq!(initial["params"]["transcript"], true);
        assert_eq!(
            initial["params"]["entries"],
            dim_client::window::INITIAL_ENTRIES
        );
        assert_eq!(
            initial["params"]["limit"],
            dim_client::window::INITIAL_ENTRIES_LIMIT
        );
        answer(&mut worker, transcript_page(asked_page(10, 1), 10, false)).await;
        worker.task_history_queue.clear();
        worker.task_history.get_mut("main").unwrap().done = true;

        worker.earlier("main", false);
        worker.poll_task_history().await.unwrap();
        let earlier = wait_sent(&sent, 1).await;
        assert_eq!(earlier["method"], "session.history.display");
        assert_eq!(earlier["params"]["tail"], true);
        assert_eq!(earlier["params"]["transcript"], true);
        assert_eq!(
            earlier["params"]["entries"],
            dim_client::window::EARLIER_ENTRIES
        );
        assert_eq!(
            earlier["params"]["limit"],
            dim_client::window::EARLIER_ENTRIES_LIMIT
        );
        assert_eq!(earlier["params"]["before"], 10);

        let (mut fallback, _receiver, sent) =
            crate::session_host::test_worker(&TRANSCRIPT_FEATURES).await;
        fallback.session_id = "s1".into();
        fallback.discover_branch("main");
        fallback.poll_task_history().await.unwrap();
        let initial = wait_sent(&sent, 0).await;
        assert_eq!(initial["method"], "session.history.display");
        assert_eq!(initial["params"]["tail"], true);
        assert_eq!(initial["params"]["transcript"], true);
        assert!(initial["params"].get("entries").is_none());
        assert_eq!(initial["params"]["limit"], 32);
    }

    fn inherited_directory(value: serde_json::Value) -> dim_client::wire::BranchDirectory {
        serde_json::from_value(value).expect("a branch directory")
    }

    fn consumed(sequence: u64, input_id: &str) -> serde_json::Value {
        json!({
            "id": format!("consumed-{sequence}"), "sequence": sequence, "create_at": 2000,
            "type": "input", "name": "consumed", "data": {"input_id": input_id}
        })
    }

    fn applied(sequence: u64, input_id: &str) -> serde_json::Value {
        json!({
            "id": format!("applied-{sequence}"), "sequence": sequence, "create_at": 2000,
            "type": "input", "name": "applied", "data": {"input_id": input_id, "mode": "append"}
        })
    }

    fn message(sequence: u64, input_id: &str, text: &str) -> serde_json::Value {
        json!({
            "id": input_id, "sequence": sequence, "create_at": 2000,
            "type": "input", "name": "message",
            "data": {"user": {"content": [{"type": "text", "text": text}]}, "mode": "append"}
        })
    }

    fn raw(sequence: u64, text: &str) -> serde_json::Value {
        json!({
            "id": format!("raw-{sequence}"), "sequence": sequence, "create_at": 2000,
            "type": "input", "name": "message",
            "data": {"blocks": [{"type": "raw", "text": text}]}
        })
    }

    async fn inherited_reply(worker: &mut Worker, page: serde_json::Value) {
        let id = worker
            .inherited
            .as_ref()
            .and_then(|inherited| inherited.request.as_ref())
            .expect("an inherited read in flight")
            .id;
        worker
            .message(Message::Response {
                id,
                result: Ok(page),
            })
            .await
            .unwrap();
    }

    async fn inherited_fail(worker: &mut Worker) {
        let id = worker
            .inherited
            .as_ref()
            .and_then(|inherited| inherited.request.as_ref())
            .expect("an inherited read in flight")
            .id;
        worker
            .message(Message::Response {
                id,
                result: Err(client::RpcError {
                    code: -32603,
                    message: "the parent read failed".into(),
                    data: None,
                }),
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_default_child_inherits_the_parent_history_up_to_its_cut() {
        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        worker.session_id = "s1".into();
        worker.default_branch = "child".into();
        worker.focus = "child".into();
        worker.directory = Some(inherited_directory(json!({
            "defaultBranchId": "child",
            "branches": [
                {"branchId": "main", "state": "open", "head": 6},
                {"branchId": "child", "parentBranchId": "main", "branchPoint": 6, "state": "open", "head": 3}
            ]
        })));
        worker.discover_branch("child");
        {
            let history = worker.task_history.get_mut("child").unwrap();
            history.done = true;
            history.window.through = Some(3);
            history.consumed.insert("root-first".into());
        }
        worker.replay("child", tell(message(1, "child-input", "edited question")));
        worker.replay("child", tell(consumed(2, "child-input")));

        worker.begin_inherited();
        worker.poll_task_history().await.unwrap();
        let branch = worker
            .inherited
            .as_ref()
            .and_then(|inherited| inherited.request.as_ref())
            .expect("the parent read is in flight")
            .branch_id
            .clone();
        assert_eq!(branch, "main", "the direct parent is read first");
        inherited_reply(
            &mut worker,
            json!({
                "events": [
                    message(1, "root-first", "first question"),
                    applied(2, "root-first"),
                    text(3, "root-answer", "the first answer"),
                    raw(4, "! echo hidden"),
                    message(5, "queued", "queued and never taken"),
                    applied(6, "queued"),
                ],
                "through": 6,
                "nextBefore": 1,
                "nextAfter": 6,
            }),
        )
        .await;

        let rows: Vec<_> = worker.inherited.as_ref().unwrap().rows().cloned().collect();
        assert_eq!(
            rows.iter().map(|row| row.text.as_str()).collect::<Vec<_>>(),
            vec!["first question", "the first answer"],
            "only the consumed question and its answer are inherited"
        );
        assert!(
            rows.iter()
                .all(|row| row.branch_id.as_deref() == Some("main")),
            "inherited rows name the line they came from"
        );
        assert!(
            rows.iter().all(|row| row.row_id.starts_with("main:")),
            "inherited row identities are separated by line"
        );
        assert_eq!(
            worker.earlier_view(),
            Earlier::AtStart,
            "the parent reached its start, so the conversation is complete"
        );
    }

    #[tokio::test]
    async fn a_boundary_zero_ancestor_is_skipped_and_the_next_ancestor_is_inherited() {
        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        worker.session_id = "s1".into();
        worker.default_branch = "child".into();
        worker.focus = "child".into();
        worker.directory = Some(inherited_directory(json!({
            "defaultBranchId": "child",
            "branches": [
                {"branchId": "main", "state": "open", "head": 6},
                {"branchId": "first", "parentBranchId": "main", "branchPoint": 6, "state": "open", "head": 2},
                {"branchId": "child", "parentBranchId": "first", "branchPoint": 0, "state": "open", "head": 2}
            ]
        })));
        worker.discover_branch("child");
        let history = worker.task_history.get_mut("child").unwrap();
        history.done = true;
        history.window.through = Some(2);

        worker.begin_inherited();
        worker.poll_task_history().await.unwrap();
        let branch = worker
            .inherited
            .as_ref()
            .and_then(|inherited| inherited.request.as_ref())
            .expect("an ancestor read is in flight")
            .branch_id
            .clone();
        assert_eq!(
            branch, "main",
            "a zero cut skips the empty direct parent but keeps its ancestor"
        );
    }

    #[tokio::test]
    async fn a_child_page_that_reaches_its_start_continues_into_the_parent() {
        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        worker.session_id = "s1".into();
        worker.default_branch = "child".into();
        worker.focus = "child".into();
        worker.directory = Some(inherited_directory(json!({
            "defaultBranchId": "child",
            "branches": [
                {"branchId": "main", "state": "open", "head": 20},
                {"branchId": "child", "parentBranchId": "main", "branchPoint": 20, "state": "open", "head": 20}
            ]
        })));
        worker.discover_branch("child");
        {
            let history = worker.task_history.get_mut("child").unwrap();
            history.done = true;
            history.window.before = Some(10);
            history.window.through = Some(20);
            history.consumed.insert("root-first".into());
        }
        worker.apply("child", tell(text(19, "child-answer", "the child answer")));

        worker.earlier("child", false);
        assert_eq!(worker.earlier_view(), Earlier::Reading);
        worker.poll_task_history().await.unwrap();
        answer(
            &mut worker,
            json!({
                "events": [
                    message(1, "child-input", "edited question"),
                    consumed(2, "child-input"),
                ],
                "through": 20,
                "nextBefore": 1,
                "nextAfter": 2,
            }),
        )
        .await;
        assert!(
            worker.task_history["child"].window.before.is_none(),
            "the child page reached the start of its own line"
        );
        worker.poll_task_history().await.unwrap();
        assert_eq!(
            worker
                .inherited
                .as_ref()
                .and_then(|inherited| inherited.request.as_ref())
                .map(|request| request.branch_id.as_str()),
            Some("main"),
            "the same earlier scroll continues into the parent"
        );
        inherited_reply(
            &mut worker,
            json!({
                "events": [
                    message(1, "root-first", "first question"),
                    applied(2, "root-first"),
                    text(3, "root-answer", "the first answer"),
                ],
                "through": 20,
                "nextBefore": 1,
                "nextAfter": 3,
            }),
        )
        .await;
        let rows: Vec<_> = worker.inherited.as_ref().unwrap().rows().cloned().collect();
        assert_eq!(
            rows.iter().map(|row| row.text.as_str()).collect::<Vec<_>>(),
            vec!["first question", "the first answer"]
        );
        assert_eq!(worker.earlier_view(), Earlier::AtStart);
    }

    #[tokio::test]
    async fn a_consumed_append_without_applied_keeps_its_place_and_is_not_pending() {
        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        worker.session_id = "s1".into();
        worker.default_branch = "child".into();
        worker.focus = "child".into();
        worker.directory = Some(inherited_directory(json!({
            "defaultBranchId": "child",
            "branches": [
                {"branchId": "main", "state": "open", "head": 4},
                {"branchId": "child", "parentBranchId": "main", "branchPoint": 4, "state": "open", "head": 2}
            ]
        })));
        worker.discover_branch("child");
        {
            let history = worker.task_history.get_mut("child").unwrap();
            history.done = true;
            history.window.through = Some(2);
        }
        worker.begin_inherited();
        worker.poll_task_history().await.unwrap();
        inherited_reply(
            &mut worker,
            json!({
                "events": [
                    text(1, "root-answer", "before the append"),
                    message(2, "appended", "appended while the parent was open"),
                    consumed(3, "appended"),
                    text(4, "root-after", "after the append"),
                ],
                "through": 4,
                "nextBefore": 1,
                "nextAfter": 4,
            }),
        )
        .await;
        let rows: Vec<_> = worker.inherited.as_ref().unwrap().rows().cloned().collect();
        assert_eq!(
            rows.iter().map(|row| row.text.as_str()).collect::<Vec<_>>(),
            vec![
                "before the append",
                "appended while the parent was open",
                "after the append"
            ],
            "the inherited append stays at its place between the parent's rows"
        );
        let appended = rows
            .iter()
            .find(|row| row.text == "appended while the parent was open")
            .unwrap();
        assert!(!appended.pending, "an inherited append is not pending");
    }

    #[tokio::test]
    async fn a_failed_parent_read_leaves_the_child_usable_and_retries() {
        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        worker.session_id = "s1".into();
        worker.default_branch = "child".into();
        worker.focus = "child".into();
        worker.directory = Some(inherited_directory(json!({
            "defaultBranchId": "child",
            "branches": [
                {"branchId": "main", "state": "open", "head": 6},
                {"branchId": "child", "parentBranchId": "main", "branchPoint": 6, "state": "open", "head": 2}
            ]
        })));
        worker.discover_branch("child");
        {
            let history = worker.task_history.get_mut("child").unwrap();
            history.done = true;
            history.window.through = Some(2);
        }
        worker.begin_inherited();
        worker.poll_task_history().await.unwrap();
        inherited_fail(&mut worker).await;
        assert_eq!(
            worker.earlier_view(),
            Earlier::Unread,
            "a failed parent read leaves earlier history to read"
        );
        assert!(
            worker.task_history["child"].error.is_none(),
            "the child line's history is not failed by the parent read"
        );

        worker.earlier("child", false);
        worker.poll_task_history().await.unwrap();
        assert!(
            worker
                .inherited
                .as_ref()
                .is_some_and(|inherited| inherited.request.is_some()),
            "scrolling up retries the parent read"
        );
    }

    #[tokio::test]
    async fn a_parent_read_does_not_take_the_child_history_request_slot() {
        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        worker.session_id = "s1".into();
        worker.default_branch = "child".into();
        worker.focus = "child".into();
        worker.directory = Some(inherited_directory(json!({
            "defaultBranchId": "child",
            "branches": [
                {"branchId": "main", "state": "open", "head": 6},
                {"branchId": "child", "parentBranchId": "main", "branchPoint": 6, "state": "open", "head": 2}
            ]
        })));
        worker.discover_branch("child");
        {
            let history = worker.task_history.get_mut("child").unwrap();
            history.done = true;
            history.window.through = Some(2);
        }
        worker.begin_inherited();
        worker.poll_task_history().await.unwrap();
        assert!(
            worker
                .inherited
                .as_ref()
                .is_some_and(|inherited| inherited.request.is_some())
        );

        worker.discover_branch("other");
        worker
            .lines
            .insert("other".into(), LineProjection::new("other"));
        worker.task_history_queue.push_back("other".into());
        worker.poll_task_history().await.unwrap();
        assert!(
            worker.task_history_request.is_some(),
            "the child keeps its own request slot while the parent read is in flight"
        );
        assert!(
            worker
                .inherited
                .as_ref()
                .is_some_and(|inherited| inherited.request.is_some()),
            "the parent read stays in its own slot"
        );
    }
    fn tool_result(sequence: u64, request: &str, call: &str, text: &str) -> serde_json::Value {
        json!({
            "id": format!("result-{sequence}"), "sequence": sequence, "create_at": 2000,
            "type": "step", "name": "tool-result",
            "data": {"turn_id": "t2", "request_id": request,
                "results": [{"call_id": call, "result": {"content": text}}]}
        })
    }

    fn compaction_start(sequence: u64) -> serde_json::Value {
        json!({
            "id": format!("compaction-start-{sequence}"), "sequence": sequence, "create_at": 2000,
            "type": "context", "name": "compaction-start",
            "data": {"through": 2, "trigger": "threshold", "strategy": "summary"}
        })
    }

    fn compaction_summary(sequence: u64, start: u64) -> serde_json::Value {
        json!({
            "id": format!("compaction-summary-{sequence}"), "sequence": sequence, "create_at": 2000,
            "type": "display", "name": "compaction",
            "data": {"start": start, "strategy": "summary"}
        })
    }

    fn tool_origin(name: &str) -> ToolUseView {
        serde_json::from_value(json!({
            "turn_id": "t2", "request_id": "r1",
            "call": {"id": "c1", "name": name, "input": {"path": "x"}}
        }))
        .expect("a tool use")
    }

    async fn inherited_worker() -> Worker {
        let features = [
            "session.create",
            "session.history",
            "session.history.latestTurn",
            "session.input.pending.blockPresence",
            "session.history.detail",
        ];
        let (mut worker, _receiver, _sent) = crate::session_host::test_worker(&features).await;
        worker.session_id = "s1".into();
        worker.default_branch = "child".into();
        worker.focus = "child".into();
        worker.reset_inherited();
        worker.directory = Some(inherited_directory(json!({
            "defaultBranchId": "child",
            "branches": [
                {"branchId": "main", "state": "open", "head": 8},
                {"branchId": "child", "parentBranchId": "main", "branchPoint": 8, "state": "open", "head": 2}
            ]
        })));
        worker.discover_branch("child");
        let history = worker.task_history.get_mut("child").unwrap();
        history.done = true;
        history.window.through = Some(2);
        worker
    }

    #[tokio::test]
    async fn inherited_tool_lookup_survives_a_replay_and_is_asked_once() {
        let mut worker = inherited_worker().await;
        worker.begin_inherited();
        worker.poll_task_history().await.unwrap();
        inherited_reply(
            &mut worker,
            json!({
                "events": [tool_result(6, "r1", "c1", "ok")],
                "through": 8,
                "nextBefore": 1,
                "nextAfter": 6,
            }),
        )
        .await;
        worker.enqueue_inherited_tool("main", "r1", "c1");
        assert_eq!(worker.inherited.as_ref().unwrap().tool_queue.len(), 1);
        worker.poll_task_history().await.unwrap();
        let id = worker
            .inherited
            .as_ref()
            .and_then(|inherited| inherited.tool_request.as_ref())
            .expect("an inherited tool read")
            .id;
        worker
            .message(Message::Response {
                id,
                result: Ok(json!({
                    "branchId": "main",
                    "through": 8,
                    "call": {
                        "turn_id": "t2",
                        "request_id": "r1",
                        "call": {"id": "c1", "name": "read", "input": {"path": "x"}}
                    }
                })),
            })
            .await
            .unwrap();
        let find = |worker: &Worker, call: &str| {
            worker
                .inherited
                .as_ref()
                .unwrap()
                .rows()
                .find(|row| row.call_id.as_deref() == Some(call))
                .cloned()
                .unwrap()
        };
        let row = find(&worker, "c1");
        assert_eq!(row.tool_name.as_deref(), Some("read"));
        assert_eq!(row.tool_input.as_ref().unwrap()["path"], json!("x"));
        worker.enqueue_inherited_tool("main", "r1", "c1");
        assert!(
            worker.inherited.as_ref().unwrap().tool_queue.is_empty(),
            "a resolved call is not asked again"
        );

        worker
            .inherited
            .as_mut()
            .unwrap()
            .refresh_all(&Default::default());
        let row = find(&worker, "c1");
        assert_eq!(row.tool_name.as_deref(), Some("read"));
        assert_eq!(row.tool_input.as_ref().unwrap()["path"], json!("x"));
    }

    #[tokio::test]
    async fn inherited_compaction_detail_survives_a_replay() {
        let mut worker = inherited_worker().await;
        worker.begin_inherited();
        worker.poll_task_history().await.unwrap();
        inherited_reply(
            &mut worker,
            json!({
                "events": [compaction_start(6), compaction_summary(7, 6)],
                "through": 8,
                "nextBefore": 1,
                "nextAfter": 7,
            }),
        )
        .await;
        let target = crate::model::view::CompactionTarget {
            session_id: "s1".into(),
            branch_id: "main".into(),
            event_id: "compaction-summary-7".into(),
            sequence: 7,
            inherited: true,
        };
        worker.compaction_targets(std::collections::BTreeSet::from([target.clone()]));
        worker.poll_compaction().await;
        assert!(worker.compaction_in_flight());
        worker.compaction_reply(Ok(json!({
            "eventId": "compaction-summary-7",
            "sequence": 7,
            "data": {
                "through": 8,
                "status": "completed",
                "retain_from": "compaction-summary-7",
                "replacement": [],
                "strategy": "summary",
                "diagnostics": {
                    "reason": "auto",
                    "trigger": "threshold",
                    "estimatedInputTokens": 300.0,
                    "entriesReplaced": 3,
                    "modelCallCount": 1,
                    "durationMs": 10,
                    "strategy": {"kind": "summary"}
                }
            }
        })));
        let state = worker
            .inherited
            .as_ref()
            .unwrap()
            .rows()
            .find_map(|row| row.compaction.as_ref()?.detail.as_ref())
            .map(|detail| detail.state.clone());
        assert_eq!(state, Some(CompactionDetailState::Loaded));

        worker
            .inherited
            .as_mut()
            .unwrap()
            .refresh_all(&Default::default());
        let state = worker
            .inherited
            .as_ref()
            .unwrap()
            .rows()
            .find_map(|row| row.compaction.as_ref()?.detail.as_ref())
            .map(|detail| detail.state.clone());
        assert_eq!(state, Some(CompactionDetailState::Loaded));
    }

    #[tokio::test]
    async fn an_inherited_timeout_notifies_once_and_retries_on_scroll() {
        let (mut worker, receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        worker.session_id = "s1".into();
        worker.default_branch = "child".into();
        worker.focus = "child".into();
        worker.directory = Some(inherited_directory(json!({
            "defaultBranchId": "child",
            "branches": [
                {"branchId": "main", "state": "open", "head": 8},
                {"branchId": "child", "parentBranchId": "main", "branchPoint": 8, "state": "open", "head": 2}
            ]
        })));
        worker.discover_branch("child");
        let history = worker.task_history.get_mut("child").unwrap();
        history.done = true;
        history.window.through = Some(2);
        worker.begin_inherited();
        worker.poll_task_history().await.unwrap();
        let old = worker
            .inherited
            .as_ref()
            .and_then(|inherited| inherited.request.as_ref())
            .unwrap()
            .id;
        worker
            .inherited
            .as_mut()
            .unwrap()
            .round
            .as_mut()
            .unwrap()
            .deadline = Instant::now();
        worker.inherited_timed_out();
        assert!(
            worker
                .inherited
                .as_ref()
                .is_some_and(|inherited| inherited.request.is_none())
        );
        assert_eq!(worker.earlier_view(), Earlier::Unread);
        let notices: Vec<_> = receiver
            .try_iter()
            .filter_map(|update| match update {
                Update::Notice(text) => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(
            notices
                .iter()
                .filter(|text| text.contains("timed out"))
                .count(),
            1
        );

        worker.earlier("child", false);
        worker.poll_task_history().await.unwrap();
        let fresh = worker
            .inherited
            .as_ref()
            .and_then(|inherited| inherited.request.as_ref())
            .unwrap()
            .id;
        assert_ne!(fresh, old);
        worker
            .message(Message::Response {
                id: old,
                result: Ok(json!({
                    "events": [text(1, "r0", "late")],
                    "through": 8,
                    "nextBefore": 1,
                    "nextAfter": 1,
                })),
            })
            .await
            .unwrap();
        assert!(worker.inherited.as_ref().unwrap().rows().next().is_none());
    }
    #[tokio::test]
    async fn a_stale_directory_is_read_before_the_parent_history() {
        let (mut worker, _receiver, _sent) = crate::session_host::test_worker(&[
            "session.create",
            "session.history",
            "session.history.latestTurn",
            "session.input.pending.blockPresence",
            "session.branches",
        ])
        .await;
        worker.session_id = "s1".into();
        worker.default_branch = "child".into();
        worker.focus = "child".into();
        worker.discover_branch("child");
        {
            let history = worker.task_history.get_mut("child").unwrap();
            history.done = true;
            history.window.through = Some(2);
        }
        worker.directory = None;
        worker.begin_inherited();
        assert!(worker.inherited.as_ref().unwrap().reading());
        worker.poll_task_history().await.unwrap();
        let id = worker
            .directory_request
            .expect("a directory read in flight");
        worker
            .message(Message::Response {
                id,
                result: Ok(json!({
                    "defaultBranchId": "child",
                    "branches": [
                        {"branchId": "main", "state": "open", "head": 8},
                        {"branchId": "child", "parentBranchId": "main", "branchPoint": 8, "state": "open", "head": 2}
                    ]
                })),
            })
            .await
            .unwrap();
        assert!(worker.inherited.as_ref().unwrap().reading());
        assert_eq!(
            worker
                .inherited
                .as_ref()
                .and_then(|inherited| inherited.request.as_ref())
                .map(|request| request.branch_id.as_str()),
            None
        );
        worker.poll_task_history().await.unwrap();
        assert_eq!(
            worker
                .inherited
                .as_ref()
                .and_then(|inherited| inherited.request.as_ref())
                .map(|request| request.branch_id.as_str()),
            Some("main")
        );
    }

    #[tokio::test]
    async fn a_newly_listed_child_rebuilds_the_inherited_chain() {
        let mut worker = inherited_worker().await;
        worker.default_branch = "new".into();
        worker.focus = "new".into();
        worker.discover_branch("new");
        {
            let history = worker.task_history.get_mut("new").unwrap();
            history.done = true;
            history.window.through = Some(2);
        }
        worker.directory = Some(inherited_directory(json!({
            "defaultBranchId": "new",
            "branches": [{"branchId":"main","state":"open","head":8}]
        })));
        worker.begin_inherited();
        assert!(worker.inherited.as_ref().unwrap().reading());
        assert!(worker.inherited.as_ref().unwrap().rows().next().is_none());
        worker.accept_directory(inherited_directory(json!({
            "defaultBranchId": "new",
            "branches": [
                {"branchId": "main", "state": "open", "head": 8},
                {"branchId": "new", "parentBranchId": "main", "branchPoint": 8,
                    "state": "open", "head": 2}
            ]
        })));
        assert!(
            worker
                .inherited
                .as_ref()
                .and_then(|inherited| inherited.request.as_ref())
                .is_none()
        );
        worker.poll_task_history().await.unwrap();
        assert_eq!(
            worker
                .inherited
                .as_ref()
                .and_then(|inherited| inherited.request.as_ref())
                .map(|request| request.branch_id.as_str()),
            Some("main")
        );
    }
    fn exec_started(sequence: u64, task: &str) -> serde_json::Value {
        json!({
            "id": format!("exec-started-{sequence}"),
            "sequence": sequence,
            "create_at": 2000,
            "type": "exec",
            "name": "started",
            "data": {
                "turn_id": "t2",
                "request_id": "r1",
                "call_id": "c2",
                "task_id": task,
                "description": format!("run {task}"),
                "output_path": "/tmp/out"
            }
        })
    }

    fn exec_ended(sequence: u64, task: &str) -> serde_json::Value {
        json!({
            "id": format!("exec-ended-{sequence}"),
            "sequence": sequence,
            "create_at": 2000,
            "type": "exec",
            "name": "ended",
            "data": {"task_id": task, "status": "completed", "result": {"content": "done"}}
        })
    }

    fn collaboration_request(sequence: u64, id: &str) -> serde_json::Value {
        json!({
            "id": id,
            "sequence": sequence,
            "create_at": 2000,
            "type": "collaboration",
            "name": "request",
            "data": {
                "turn_id": "t2",
                "request_id": "r1",
                "call_id": "c1",
                "target": {"kind": "agent", "agent_id": "helper"},
                "prompt": "help"
            }
        })
    }

    fn collaboration_result(sequence: u64, request: &str) -> serde_json::Value {
        json!({
            "id": format!("collaboration-result-{sequence}"),
            "sequence": sequence,
            "create_at": 2000,
            "type": "collaboration",
            "name": "result",
            "data": {
                "request_event_id": request,
                "agent_id": "helper",
                "session_id": "member",
                "text": "done",
                "status": "completed"
            }
        })
    }

    fn sample_inherited_events() -> Vec<serde_json::Value> {
        vec![
            said(1, "old input"),
            text(
                2,
                "r0",
                "part one with a literal <thinking>example</thinking> tail",
            ),
            tool_use_start(3, "r1", "c1"),
            tool_result(4, "r1", "c1", "tool output"),
            exec_started(5, "task-a"),
            exec_ended(6, "task-a"),
            collaboration_request(7, "collab-7"),
            collaboration_result(8, "collab-7"),
            compaction_start(9),
            compaction_summary(10, 9),
            message(11, "q2", "queued input"),
            applied(12, "q2"),
            input_deleted(13, "withdrawn"),
            text(14, "r2", "<thinking>literal example</thinking> after"),
            consumed(15, "q2"),
            exec_started(16, "task-b"),
        ]
    }

    fn inherited_row_signature(row: &ViewRow) -> String {
        format!(
            "{:?}|{}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}",
            row.kind,
            row.text,
            row.branch_id,
            row.call_id,
            row.tool_name,
            row.tool_input,
            row.result_text,
            row.compaction.as_ref().map(|view| (
                &view.state,
                &view.text,
                view.detail.as_ref().map(|detail| (
                    &detail.event_id,
                    detail.sequence,
                    &detail.state
                ))
            )),
            row.pending
        )
    }

    async fn inherited_rows_per_page(pages: Vec<serde_json::Value>) -> Vec<Vec<String>> {
        let mut worker = inherited_worker().await;
        worker.directory = Some(inherited_directory(json!({
            "defaultBranchId": "child",
            "branches": [
                {"branchId": "main", "state": "open", "head": 30},
                {"branchId": "child", "parentBranchId": "main", "branchPoint": 30, "state": "open", "head": 2}
            ]
        })));
        worker
            .task_history
            .get_mut("child")
            .unwrap()
            .consumed
            .insert("q2".into());
        worker.begin_inherited();
        let mut seen = Vec::new();
        let count = pages.len();
        for (index, page) in pages.into_iter().enumerate() {
            if index > 0 {
                worker.earlier("child", false);
            }
            worker.poll_task_history().await.unwrap();
            worker
                .inherited
                .as_mut()
                .unwrap()
                .round
                .as_mut()
                .unwrap()
                .pages_left = 1;
            inherited_reply(&mut worker, page).await;
            seen.push(
                worker
                    .inherited
                    .as_ref()
                    .unwrap()
                    .rows()
                    .map(|row| inherited_row_signature(row))
                    .collect::<Vec<_>>(),
            );
            assert!(
                index + 1 == count || !worker.inherited.as_ref().unwrap().reading(),
                "one page ends its round"
            );
        }
        seen
    }

    async fn inherited_rows_for(page: serde_json::Value) -> Vec<String> {
        inherited_rows_per_page(vec![page])
            .await
            .pop()
            .expect("one page")
    }

    fn inherited_page(
        events: &[serde_json::Value],
        next_before: u64,
        next_after: u64,
    ) -> serde_json::Value {
        json!({
            "events": events,
            "through": 30,
            "nextBefore": next_before,
            "nextAfter": next_after,
        })
    }

    #[tokio::test]
    async fn every_pagination_boundary_replays_the_same_inherited_rows() {
        let events = sample_inherited_events();
        for event in &events {
            tell(event.clone());
        }
        let last = events.len() as u64;
        let whole = inherited_rows_for(inherited_page(&events, 1, last)).await;
        let text = whole.join("\n");
        assert!(text.contains("part one"), "{text}");
        assert!(text.contains("tool output"), "{text}");
        assert!(text.contains("MemberResult"), "{text}");
        assert!(text.contains("Compaction"), "{text}");
        assert!(text.contains("queued input"), "{text}");
        assert!(!text.contains("withdrawn"), "{text}");
        for boundary in 1..events.len() {
            let suffix = inherited_rows_for(inherited_page(
                &events[boundary..],
                boundary as u64 + 1,
                last,
            ))
            .await;
            let per_page = inherited_rows_per_page(vec![
                inherited_page(&events[boundary..], boundary as u64 + 1, last),
                inherited_page(&events[..boundary], 1, boundary as u64),
            ])
            .await;
            assert_eq!(per_page[0], suffix, "suffix at boundary {boundary}");
            assert_eq!(per_page[1], whole, "full replay at boundary {boundary}");
        }
    }
    #[tokio::test]
    async fn a_finished_background_line_does_not_restart_a_stopped_inherited_read() {
        let mut worker = inherited_worker().await;
        worker.begin_inherited();
        let inherited = worker.inherited.as_mut().unwrap();
        inherited.round = None;
        inherited.request = None;
        worker.finish_window("child");
        let inherited = worker.inherited.as_ref().unwrap();
        assert!(!inherited.reading());
        assert!(inherited.request.is_none());
    }

    #[tokio::test]
    async fn an_expired_round_stops_reads_and_retries_on_scroll() {
        let mut worker = inherited_worker().await;
        worker.begin_inherited();
        worker.poll_task_history().await.unwrap();
        worker
            .inherited
            .as_mut()
            .unwrap()
            .round
            .as_mut()
            .unwrap()
            .deadline = Instant::now();
        worker.inherited_timed_out();
        let inherited = worker.inherited.as_ref().unwrap();
        assert!(!inherited.reading());
        assert!(inherited.request.is_none());
        assert!(worker.directory_request.is_none());
        assert_eq!(worker.earlier_view(), Earlier::Unread);
        worker.earlier("child", false);
        assert!(worker.inherited.as_ref().unwrap().reading());
    }

    #[tokio::test]
    async fn the_root_default_keeps_its_history_cursor() {
        let features = [
            "session.create",
            "session.history",
            "session.history.latestTurn",
            "session.input.pending.blockPresence",
            "session.history.display",
            "session.history.detail",
            "session.history.display.transcript",
        ];
        let (mut worker, _receiver, _sent) = crate::session_host::test_worker(&features).await;
        worker.session_id = "s1".into();
        worker.default_branch = ROOT_BRANCH_ID.into();
        worker.focus = ROOT_BRANCH_ID.into();
        worker.discover_branch(ROOT_BRANCH_ID);
        worker.task_history_request = Some(HistoryRequest {
            id: 7,
            session_id: "s1".into(),
            branch_id: ROOT_BRANCH_ID.into(),
            current: true,
            stage: ReadStage::History,
        });
        worker
            .message(Message::Response {
                id: 7,
                result: Ok(json!({
                    "items": [message(2, "root-input", "hello")],
                    "through": 4,
                    "nextBefore": 2,
                    "nextAfter": 4,
                    "done": true,
                })),
            })
            .await
            .unwrap();
        assert_eq!(worker.task_history[ROOT_BRANCH_ID].window.before, Some(2));
    }
    #[tokio::test]
    async fn a_child_page_records_consumed_inputs_before_splitting_pages() {
        let mut worker = inherited_worker().await;
        worker.task_history.get_mut("child").unwrap().window = Default::default();
        worker.task_history_request = Some(HistoryRequest {
            id: 3,
            session_id: "s1".into(),
            branch_id: "child".into(),
            current: true,
            stage: ReadStage::History,
        });
        worker
            .message(Message::Response {
                id: 3,
                result: Ok(json!({
                    "events": [text(3, "r0", "newer text")],
                    "through": 4,
                    "nextBefore": 3,
                    "nextAfter": 3,
                })),
            })
            .await
            .unwrap();
        worker.earlier("child", false);
        worker.poll_task_history().await.unwrap();
        answer(
            &mut worker,
            json!({
                "events": [
                    message(1, "q", "inherited question"),
                    consumed(2, "q"),
                ],
                "through": 4,
                "nextBefore": 1,
                "nextAfter": 2,
            }),
        )
        .await;
        assert!(
            worker.task_history["child"].consumed.contains("q"),
            "the earlier child page records consumed before it is split: {:?}",
            worker.task_history["child"].consumed
        );
        worker.task_history.get_mut("child").unwrap().done = true;
        worker.begin_inherited();
        worker.poll_task_history().await.unwrap();
        inherited_reply(
            &mut worker,
            json!({
                "events": [message(1, "q", "inherited question")],
                "through": 8,
                "nextBefore": 1,
                "nextAfter": 1,
            }),
        )
        .await;
        assert_eq!(
            worker
                .inherited
                .as_ref()
                .unwrap()
                .rows()
                .map(|row| row.text.as_str())
                .collect::<Vec<_>>(),
            vec!["inherited question"]
        );
    }
    #[tokio::test]
    async fn leaving_an_inherited_compaction_clears_loading_and_allows_a_new_request() {
        let mut worker = inherited_worker().await;
        worker.begin_inherited();
        worker.poll_task_history().await.unwrap();
        inherited_reply(
            &mut worker,
            json!({
                "events": [compaction_start(7), compaction_summary(8, 7)],
                "through": 8,
                "nextBefore": 1,
                "nextAfter": 8,
            }),
        )
        .await;
        let row = worker
            .inherited
            .as_ref()
            .unwrap()
            .rows()
            .find(|row| row.compaction.is_some())
            .cloned()
            .expect("a compaction row");
        let detail = row.compaction.as_ref().unwrap().detail.as_ref().unwrap();
        let target = crate::model::view::CompactionTarget {
            session_id: "s1".into(),
            branch_id: "main".into(),
            event_id: detail.event_id.clone(),
            sequence: detail.sequence,
            inherited: true,
        };
        worker.compaction_targets(std::collections::BTreeSet::from([target.clone()]));
        worker.poll_compaction().await;
        let state = worker
            .inherited
            .as_ref()
            .unwrap()
            .rows()
            .find(|row| row.compaction.is_some())
            .and_then(|row| {
                row.compaction
                    .as_ref()
                    .and_then(|view| view.detail.as_ref())
                    .map(|detail| detail.state.clone())
            });
        assert_eq!(state, Some(CompactionDetailState::Loading));
        worker.focus = "main".into();
        worker.compaction_targets(Default::default());
        let state = worker
            .inherited
            .as_ref()
            .unwrap()
            .rows()
            .find(|row| row.compaction.is_some())
            .and_then(|row| {
                row.compaction
                    .as_ref()
                    .and_then(|view| view.detail.as_ref())
                    .map(|detail| detail.state.clone())
            });
        assert_eq!(state, Some(CompactionDetailState::Unloaded));
    }
    #[tokio::test]
    async fn a_directory_update_keeps_matching_segments_and_rebuilds_others() {
        let mut worker = inherited_worker().await;
        worker.begin_inherited();
        worker.poll_task_history().await.unwrap();
        inherited_reply(
            &mut worker,
            json!({
                "events": [text(7, "r1", "parent text")],
                "through": 8,
                "nextBefore": 1,
                "nextAfter": 8,
            }),
        )
        .await;
        let before = worker.inherited.as_ref().unwrap().segments[0].window.before;
        {
            let inherited = worker.inherited.as_ref().unwrap();
            assert!(inherited.segments[0].done, "the page reached the start");
            assert_eq!(inherited.segments[0].events.len(), 1);
            assert!(!inherited.reading());
        }
        worker.accept_directory(inherited_directory(json!({
            "defaultBranchId": "child",
            "branches": [
                {"branchId": "main", "state": "open", "head": 8},
                {"branchId": "child", "parentBranchId": "main", "branchPoint": 8, "state": "open", "head": 2}
            ]
        })));
        assert_eq!(
            worker.inherited.as_ref().unwrap().segments[0].window.before,
            before
        );
        assert_eq!(
            worker
                .inherited
                .as_ref()
                .unwrap()
                .rows()
                .map(|row| row.text.as_str())
                .collect::<Vec<_>>(),
            vec!["parent text"]
        );
        worker.accept_directory(inherited_directory(json!({
            "defaultBranchId": "child",
            "branches": [
                {"branchId": "main", "state": "open", "head": 7},
                {"branchId": "child", "parentBranchId": "main", "branchPoint": 7, "state": "open", "head": 2}
            ]
        })));
        assert!(!worker.inherited.as_ref().unwrap().reading());
        assert!(worker.inherited.as_ref().unwrap().rows().next().is_none());
        worker.earlier("child", false);
        assert!(worker.inherited.as_ref().unwrap().reading());
    }

    #[tokio::test]
    async fn a_directory_without_the_default_branch_stops_and_asks_again() {
        let mut worker = inherited_worker().await;
        worker.begin_inherited();
        worker.poll_task_history().await.unwrap();
        worker.accept_directory(inherited_directory(json!({
            "defaultBranchId": "child",
            "branches": [
                {"branchId": "main", "state": "open", "head": 8}
            ]
        })));
        let inherited = worker.inherited.as_ref().unwrap();
        assert!(!inherited.reading());
        assert!(worker.directory.is_some(), "a partial directory is kept");
        assert_eq!(worker.earlier_view(), Earlier::Unread);
        worker.earlier("child", false);
        assert!(worker.inherited.as_ref().unwrap().reading());
    }
    #[tokio::test]
    async fn a_matching_reconnect_chain_keeps_reading_and_a_new_chain_restarts() {
        let mut worker = inherited_worker().await;
        worker.begin_inherited();
        let deadline = worker
            .inherited
            .as_ref()
            .unwrap()
            .round
            .as_ref()
            .unwrap()
            .deadline;
        let pages = worker
            .inherited
            .as_ref()
            .unwrap()
            .round
            .as_ref()
            .unwrap()
            .pages_left;
        let (segments, reaches_root) = worker.ancestor_chain().unwrap();
        worker
            .inherited
            .as_mut()
            .unwrap()
            .apply_chain(segments, reaches_root);
        let inherited = worker.inherited.as_ref().unwrap();
        assert!(inherited.reading());
        assert_eq!(inherited.round.as_ref().unwrap().deadline, deadline);
        assert_eq!(inherited.round.as_ref().unwrap().pages_left, pages);
        worker.inherited.as_mut().unwrap().apply_chain(
            vec![dim_client::window::AncestorSegmentSpec {
                branch_id: "main".into(),
                cut: 7,
            }],
            true,
        );
        let inherited = worker.inherited.as_ref().unwrap();
        assert!(inherited.reading(), "a reconnect keeps the round open");
        assert_eq!(inherited.segments[0].cut(), 7);
        assert!(inherited.rows().next().is_none());
    }
    #[tokio::test]
    async fn a_directory_that_arrives_under_another_focus_starts_when_returning() {
        let mut worker = inherited_worker().await;
        worker.directory = None;
        worker.focus = "main".into();
        worker.accept_directory(inherited_directory(json!({
            "defaultBranchId": "child",
            "branches": [
                {"branchId": "main", "state": "open", "head": 8},
                {"branchId": "child", "parentBranchId": "main", "branchPoint": 8, "state": "open", "head": 2}
            ]
        })));
        assert!(!worker.inherited.as_ref().unwrap().reading());
        worker.focus = "child".into();
        worker.begin_inherited();
        assert!(worker.inherited.as_ref().unwrap().reading());
    }
    #[tokio::test]
    async fn copy_keeps_the_base_behavior_for_a_running_main_turn() {
        for (page, expected) in [
            (
                json!({
                    "events": [
                        turn_start(1),
                        model_start(2, "r1"),
                        text(3, "r1", "written so far"),
                        output_end(4, "r1"),
                    ],
                    "through": 5,
                    "nextBefore": 1,
                    "nextAfter": 4,
                }),
                "written so far",
            ),
            (
                json!({
                    "events": [
                        turn_start(1),
                        model_start(2, "r1"),
                        text(3, "r1", "before the interjection"),
                        message(4, "interjection", "a user aside"),
                        output_end(5, "r1"),
                        turn_end(6),
                    ],
                    "through": 7,
                    "nextBefore": 1,
                    "nextAfter": 6,
                }),
                "before the interjection",
            ),
        ] {
            let mut worker = crate::session_host::test_worker_with_history(
                &crate::session_host::TEST_FEATURES,
                vec![page],
            )
            .await
            .0;
            worker.session_id = "s1".into();
            worker.default_branch = ROOT_BRANCH_ID.into();
            worker.focus = ROOT_BRANCH_ID.into();
            assert_eq!(
                worker.last_assistant_message().await.unwrap(),
                Some(expected.into())
            );
        }
    }

    #[tokio::test]
    async fn copy_reads_a_complete_inherited_reply_across_pages() {
        let mut worker = crate::session_host::test_worker_with_history(
            &crate::session_host::TEST_FEATURES,
            vec![
                json!({
                    "events": [],
                    "through": 2,
                    "nextBefore": 1,
                    "nextAfter": 2,
                }),
                json!({
                    "events": [
                        text(4, "r1", "part two"),
                        output_end(5, "r1"),
                        turn_end(6),
                    ],
                    "through": 8,
                    "nextBefore": 4,
                    "nextAfter": 6,
                }),
                json!({
                    "events": [
                        turn_start(1),
                        model_start(2, "r1"),
                        text(3, "r1", "part one "),
                    ],
                    "through": 8,
                    "nextBefore": 1,
                    "nextAfter": 3,
                }),
            ],
        )
        .await
        .0;
        worker.session_id = "s1".into();
        worker.default_branch = "child".into();
        worker.focus = "child".into();
        worker.directory = Some(inherited_directory(json!({
            "defaultBranchId": "child",
            "branches": [
                {"branchId": "main", "state": "open", "head": 8},
                {"branchId": "child", "parentBranchId": "main", "branchPoint": 8, "state": "open", "head": 2}
            ]
        })));
        assert_eq!(
            worker.last_assistant_message().await.unwrap(),
            Some("part one part two".into())
        );
    }
    #[tokio::test]
    async fn a_pending_inherited_tool_does_not_consume_the_next_ancestor_or_block_current_history()
    {
        let mut worker = inherited_worker().await;
        worker.begin_inherited();
        worker.poll_task_history().await.unwrap();
        inherited_reply(
            &mut worker,
            json!({
                "events": [
                    tool_result(6, "r1", "c1", "first"),
                    tool_result(7, "r1", "c2", "second"),
                ],
                "through": 8,
                "nextBefore": 1,
                "nextAfter": 7,
            }),
        )
        .await;
        worker.enqueue_inherited_tool("main", "r1", "c1");
        worker.enqueue_inherited_tool("main", "r1", "c2");
        assert_eq!(worker.inherited.as_ref().unwrap().tool_queue.len(), 2);
        {
            let history = worker.task_history.get_mut("child").unwrap();
            history.window.before = Some(5);
            history.done = true;
        }
        worker.earlier("child", false);
        worker.poll_task_history().await.unwrap();
        let inherited = worker.inherited.as_ref().unwrap();
        assert!(inherited.tool_request.is_some());
        assert_eq!(inherited.tool_queue.len(), 1);
        assert!(matches!(
            worker
                .task_history_request
                .as_ref()
                .map(|request| &request.stage),
            Some(ReadStage::History)
        ));
        assert_eq!(
            worker
                .task_history_request
                .as_ref()
                .map(|request| request.branch_id.as_str()),
            Some("child")
        );
        assert_eq!(worker.tool_origins.len(), 0);
        worker.task_history_request = Some(HistoryRequest {
            id: 90,
            session_id: "s1".into(),
            branch_id: "child".into(),
            current: true,
            stage: ReadStage::Goal,
        });
        worker.poll_task_history().await.unwrap();
        assert!(
            worker
                .inherited
                .as_ref()
                .is_some_and(|inherited| inherited.tool_request.is_some())
        );
        assert_eq!(
            worker.task_history_request.as_ref().unwrap().id,
            90,
            "an inherited tool does not take the ordinary slot"
        );
    }
    #[tokio::test]
    async fn a_directory_change_keeps_the_running_round_deadline_and_page_budget() {
        let mut worker = inherited_worker().await;
        worker.begin_inherited();
        let deadline = worker
            .inherited
            .as_ref()
            .unwrap()
            .round
            .as_ref()
            .unwrap()
            .deadline;
        let pages = worker
            .inherited
            .as_ref()
            .unwrap()
            .round
            .as_ref()
            .unwrap()
            .pages_left;
        worker.accept_directory(inherited_directory(json!({
            "defaultBranchId": "child",
            "branches": [
                {"branchId": "main", "state": "open", "head": 7},
                {"branchId": "child", "parentBranchId": "main", "branchPoint": 7, "state": "open", "head": 2}
            ]
        })));
        let inherited = worker.inherited.as_ref().unwrap();
        assert!(inherited.reading());
        assert_eq!(inherited.round.as_ref().unwrap().deadline, deadline);
        assert_eq!(inherited.round.as_ref().unwrap().pages_left, pages);
    }

    #[tokio::test]
    async fn a_daemon_without_branch_directory_support_stops_instead_of_waiting() {
        let mut worker = inherited_worker().await;
        worker.directory = None;
        worker
            .inherited
            .as_mut()
            .unwrap()
            .start_round(Vec::new(), false);
        worker.poll_task_history().await.unwrap();
        let inherited = worker.inherited.as_ref().unwrap();
        assert!(!inherited.reading());
        assert!(worker.directory_request.is_none());
    }

    #[tokio::test]
    async fn the_first_frame_holds_for_one_ancestor_round_and_never_reverts() {
        let features = [
            "session.create",
            "session.history",
            "session.history.latestTurn",
            "session.input.pending.blockPresence",
            "session.history.detail",
        ];
        let (mut worker, mut receiver, _sent) = crate::session_host::test_worker(&features).await;
        worker.session_id = "s1".into();
        worker.default_branch = "child".into();
        worker.focus = "child".into();
        worker.reset_inherited();
        worker.directory = Some(inherited_directory(json!({
            "defaultBranchId": "child",
            "branches": [
                {"branchId": "main", "state": "open", "head": 8},
                {"branchId": "child", "parentBranchId": "main", "branchPoint": 8, "state": "open", "head": 2}
            ]
        })));
        worker.discover_branch("child");
        {
            let history = worker.task_history.get_mut("child").unwrap();
            history.done = true;
            history.window_complete = true;
            history.window.through = Some(2);
        }
        worker.begin_inherited();
        worker.poll_task_history().await.unwrap();
        worker.publish();
        let held = published(&mut receiver);
        assert!(
            !held.history_complete,
            "the first frame waits for the first ancestor round"
        );
        assert!(
            held.rows.iter().all(|row| row.branch_id.is_none()),
            "no half round is shown"
        );
        worker.inherited.as_mut().unwrap().first_frame_deadline = Some(Instant::now());
        worker.inherited_timed_out();
        worker.publish();
        let released = published(&mut receiver);
        assert!(
            released.history_complete,
            "the child is drawn after the wait"
        );
        inherited_reply(
            &mut worker,
            json!({
                "events": [
                    message(1, "first", "first question"),
                    consumed(2, "first"),
                    text(3, "r1", "first answer"),
                ],
                "through": 8,
                "nextBefore": 1,
                "nextAfter": 3,
            }),
        )
        .await;
        worker.publish();
        let ended = published(&mut receiver);
        assert!(ended.history_complete, "a released frame never turns false");
        assert_eq!(
            ended
                .rows
                .iter()
                .map(|row| row.branch_id.as_deref())
                .collect::<Vec<_>>(),
            vec![Some("main"), Some("main")]
        );
    }

    #[tokio::test]
    async fn an_all_zero_ancestor_chain_finishes_without_reading_the_directory() {
        let features = [
            "session.create",
            "session.history",
            "session.history.latestTurn",
            "session.input.pending.blockPresence",
            "session.branches",
        ];
        let (mut worker, _receiver, sent) = crate::session_host::test_worker(&features).await;
        worker.session_id = "s1".into();
        worker.default_branch = "second".into();
        worker.focus = "second".into();
        worker.reset_inherited();
        worker.directory = Some(inherited_directory(json!({
            "defaultBranchId": "second",
            "branches": [
                {"branchId": "main", "state": "open", "head": 4},
                {"branchId": "first", "parentBranchId": "main", "branchPoint": 0, "state": "open", "head": 2},
                {"branchId": "second", "parentBranchId": "first", "branchPoint": 0, "state": "open", "head": 2}
            ]
        })));
        worker.discover_branch("second");
        {
            let history = worker.task_history.get_mut("second").unwrap();
            history.done = true;
            history.window_complete = true;
            history.window.through = Some(2);
        }
        worker.task_history_queue.clear();
        worker.begin_inherited();
        worker.poll_task_history().await.unwrap();
        let inherited = worker.inherited.as_ref().unwrap();
        assert!(
            !inherited.reading(),
            "the all-zero chain is complete at once"
        );
        assert!(inherited.is_at_start());
        assert_eq!(worker.earlier_view(), Earlier::AtStart);
        assert!(
            !sent
                .lock()
                .unwrap()
                .iter()
                .any(|request| request["method"] == "session.branches"),
            "a complete all-zero chain is not looked up again"
        );
    }

    #[tokio::test]
    async fn an_ancestor_chain_update_keeps_loaded_segments_before_and_details() {
        let mut worker = inherited_worker().await;
        worker.directory = Some(inherited_directory(json!({
            "defaultBranchId": "child",
            "branches": [
                {"branchId": "first", "state": "open", "head": 8},
                {"branchId": "child", "parentBranchId": "first", "branchPoint": 8, "state": "open", "head": 2}
            ]
        })));
        worker.begin_inherited();
        worker.poll_task_history().await.unwrap();
        inherited_reply(
            &mut worker,
            json!({
                "events": [tool_result(6, "r1", "c1", "ok")],
                "through": 8,
                "nextBefore": 5,
                "nextAfter": 6,
            }),
        )
        .await;
        worker.set_inherited_tool_lookup("first", "r1", "c1", Some(tool_origin("read")));
        let before = worker.inherited.as_ref().unwrap().segments[0].window.before;
        let events = worker.inherited.as_ref().unwrap().segments[0].events.len();
        worker.inherited.as_mut().unwrap().apply_chain(
            vec![dim_client::window::AncestorSegmentSpec {
                branch_id: "first".into(),
                cut: 8,
            }],
            false,
        );
        {
            let inherited = worker.inherited.as_ref().unwrap();
            assert_eq!(inherited.segments[0].window.before, before);
            assert_eq!(inherited.segments[0].events.len(), events);
            assert!(inherited.reading());
        }
        worker.inherited.as_mut().unwrap().apply_chain(
            vec![
                dim_client::window::AncestorSegmentSpec {
                    branch_id: "first".into(),
                    cut: 8,
                },
                dim_client::window::AncestorSegmentSpec {
                    branch_id: "main".into(),
                    cut: 4,
                },
            ],
            true,
        );
        worker
            .inherited
            .as_mut()
            .unwrap()
            .refresh_all(&Default::default());
        let inherited = worker.inherited.as_ref().unwrap();
        assert_eq!(inherited.segments.len(), 2);
        assert_eq!(inherited.segments[0].window.before, before);
        let row = inherited
            .rows()
            .find(|row| row.call_id.as_deref() == Some("c1"))
            .expect("the loaded tool row");
        assert_eq!(row.tool_name.as_deref(), Some("read"));
    }

    #[tokio::test]
    async fn a_water_level_read_in_flight_is_replaced_by_the_body_before_inheriting() {
        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        worker.session_id = "s1".into();
        worker.discover_branch("b");
        worker.task_history_request = Some(HistoryRequest {
            id: 7,
            session_id: "s1".into(),
            branch_id: "b".into(),
            current: true,
            stage: ReadStage::Cut,
        });
        worker.line_projection("b");
        assert!(
            !worker.task_history_request.as_ref().unwrap().current,
            "the in-flight water-level read is dropped"
        );
        assert!(worker.task_history_queue.iter().any(|id| id == "b"));
        worker
            .message(Message::Response {
                id: 7,
                result: Ok(json!({"branchId": "b", "through": 3})),
            })
            .await
            .unwrap();
        assert!(
            !worker.task_history["b"].window_complete,
            "the late water-level reply is ignored"
        );
        worker.poll_task_history().await.unwrap();
        assert!(matches!(
            worker
                .task_history_request
                .as_ref()
                .map(|request| &request.stage),
            Some(ReadStage::History)
        ));
        assert_eq!(
            worker
                .task_history_request
                .as_ref()
                .map(|request| request.branch_id.as_str()),
            Some("b")
        );
    }

    #[tokio::test]
    async fn an_inherited_and_a_main_tool_read_keep_separate_slots_across_a_focus_change() {
        let mut worker = inherited_worker().await;
        worker.begin_inherited();
        worker.poll_task_history().await.unwrap();
        inherited_reply(
            &mut worker,
            json!({
                "events": [tool_result(6, "r1", "c1", "ok")],
                "through": 8,
                "nextBefore": 1,
                "nextAfter": 6,
            }),
        )
        .await;
        worker.replay("main", tell(tool_result(6, "r1", "c1", "ok")));
        assert!(worker.tool_origin_needed("main", "r1", "c1"));
        worker.task_history_queue.clear();
        worker
            .task_history
            .get_mut("child")
            .unwrap()
            .window_complete = true;
        worker.enqueue_inherited_tool("main", "r1", "c1");
        worker
            .tool_origins
            .push_back(("main".into(), "r1".into(), "c1".into()));
        worker.task_history_request = None;
        worker.poll_task_history().await.unwrap();
        assert!(
            worker
                .inherited
                .as_ref()
                .is_some_and(|inherited| inherited.tool_request.is_some())
        );
        assert!(matches!(
            worker
                .task_history_request
                .as_ref()
                .map(|request| &request.stage),
            Some(ReadStage::ToolOrigin { .. })
        ));
        let id = worker
            .inherited
            .as_ref()
            .and_then(|inherited| inherited.tool_request.as_ref())
            .unwrap()
            .id;
        worker.focus = "main".into();
        worker
            .message(Message::Response {
                id,
                result: Ok(json!({
                    "branchId": "main",
                    "through": 8,
                    "call": {
                        "turn_id": "t2",
                        "request_id": "r1",
                        "call": {"id": "c1", "name": "read", "input": {"path": "x"}}
                    }
                })),
            })
            .await
            .unwrap();
        let inherited = worker.inherited.as_ref().unwrap();
        let row = inherited
            .rows()
            .find(|row| row.call_id.as_deref() == Some("c1"))
            .expect("the inherited row");
        assert_eq!(row.tool_name.as_deref(), Some("read"));
        let main = worker
            .projection
            .rows()
            .iter()
            .find(|row| row.call_id.as_deref() == Some("c1"))
            .expect("the main row");
        assert!(!main.tool_lookup_done, "the ordinary copy is untouched");
    }

    #[tokio::test]
    async fn a_directory_request_keeps_the_round_until_its_reply_or_deadline() {
        async fn directory_worker() -> Worker {
            let features = [
                "session.create",
                "session.history",
                "session.history.latestTurn",
                "session.input.pending.blockPresence",
                "session.history.detail",
                "session.branches",
            ];
            let (mut worker, _receiver, _sent) = crate::session_host::test_worker(&features).await;
            worker.session_id = "s1".into();
            worker.default_branch = "child".into();
            worker.focus = "child".into();
            worker.reset_inherited();
            worker.discover_branch("child");
            let history = worker.task_history.get_mut("child").unwrap();
            history.done = true;
            history.window.through = Some(2);
            worker
        }
        let mut worker = directory_worker().await;
        worker.begin_inherited();
        worker.poll_task_history().await.unwrap();
        let first = worker
            .directory_request
            .expect("the directory read is in flight");
        assert!(worker.inherited.as_ref().unwrap().round.is_some());
        worker.poll_task_history().await.unwrap();
        assert_eq!(worker.directory_request, Some(first));
        assert!(
            worker.inherited.as_ref().unwrap().round.is_some(),
            "another poll keeps the directory round"
        );
        worker.directory_reply(Ok(json!({
            "defaultBranchId": "child",
            "branches": [
                {"branchId": "main", "state": "open", "head": 8},
                {"branchId": "child", "parentBranchId": "main", "branchPoint": 8, "state": "open", "head": 2}
            ]
        })));
        worker.poll_task_history().await.unwrap();
        assert_eq!(
            worker
                .inherited
                .as_ref()
                .and_then(|inherited| inherited.request.as_ref())
                .map(|request| request.branch_id.as_str()),
            Some("main"),
            "the same round reads the parent after the directory"
        );
        assert!(worker.inherited.as_ref().unwrap().round.is_some());

        let mut worker = directory_worker().await;
        worker.begin_inherited();
        worker.poll_task_history().await.unwrap();
        let first = worker
            .directory_request
            .expect("the directory read is in flight");
        worker
            .inherited
            .as_mut()
            .unwrap()
            .round
            .as_mut()
            .unwrap()
            .deadline = Instant::now();
        worker.inherited_timed_out();
        assert!(worker.directory_request.is_none());
        assert!(worker.inherited.as_ref().unwrap().round.is_none());
        worker.earlier("child", false);
        worker.poll_task_history().await.unwrap();
        let second = worker
            .directory_request
            .expect("the next scroll asks again");
        assert_ne!(first, second);
    }

    #[tokio::test]
    async fn a_finished_child_window_continues_into_the_parent_without_done() {
        let mut worker = inherited_worker().await;
        worker.begin_inherited();
        worker.poll_task_history().await.unwrap();
        inherited_reply(
            &mut worker,
            json!({
                "events": [message(7, "q7", "older question")],
                "through": 8,
                "nextBefore": 5,
                "nextAfter": 7,
            }),
        )
        .await;
        worker.end_inherited_round();
        {
            let history = worker.task_history.get_mut("child").unwrap();
            history.done = false;
            history.window_complete = true;
            history.window.before = None;
        }
        worker.cursors.insert("child".into(), 2);
        worker.earlier("child", false);
        worker.poll_task_history().await.unwrap();
        let request = worker
            .inherited
            .as_ref()
            .and_then(|inherited| inherited.request.as_ref())
            .expect("the parent read is in flight");
        assert_eq!(request.branch_id, "main");
        assert_eq!(
            worker.inherited.as_ref().unwrap().segments[0].window.before,
            Some(5),
            "the parent cursor continues where it stopped"
        );
    }

    #[tokio::test]
    async fn a_root_default_keeps_no_inheritance_data() {
        let pages = vec![
            json!({
                "events": [message(4, "q4", "four"), consumed(5, "q4")],
                "through": 8,
                "nextBefore": 3,
                "nextAfter": 5,
            }),
            json!({
                "events": [message(1, "q1", "one"), consumed(2, "q1")],
                "through": 8,
                "nextBefore": 1,
                "nextAfter": 2,
            }),
        ];
        let (mut worker, _receiver, _sent) = crate::session_host::test_worker_with_history(
            &crate::session_host::TEST_FEATURES,
            pages,
        )
        .await;
        worker.session_id = "s1".into();
        worker.default_branch = ROOT_BRANCH_ID.into();
        worker.focus = ROOT_BRANCH_ID.into();
        worker.discover_branch(ROOT_BRANCH_ID);
        worker.poll_task_history().await.unwrap();
        answer(
            &mut worker,
            json!({
                "events": [message(4, "q4", "four"), consumed(5, "q4")],
                "through": 8,
                "nextBefore": 3,
                "nextAfter": 5,
            }),
        )
        .await;
        worker.task_history.get_mut(ROOT_BRANCH_ID).unwrap().done = true;
        worker.earlier(ROOT_BRANCH_ID, false);
        worker.poll_task_history().await.unwrap();
        answer(
            &mut worker,
            json!({
                "events": [message(1, "q1", "one"), consumed(2, "q1")],
                "through": 8,
                "nextBefore": 1,
                "nextAfter": 2,
            }),
        )
        .await;
        worker.replay(ROOT_BRANCH_ID, tell(consumed(9, "live")));
        assert!(
            worker.task_history[ROOT_BRANCH_ID].consumed.is_empty(),
            "the root branch does not keep inherited consumed inputs"
        );
        assert!(worker.inherited.is_none());
    }

    #[tokio::test]
    async fn promoting_the_shown_line_keeps_history_complete() {
        let (mut worker, mut receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        worker.session_id = "s1".into();
        worker.default_branch = "line-a".into();
        worker.focus = "line-b".into();
        worker.discover_branch("line-b");
        {
            let history = worker.task_history.get_mut("line-b").unwrap();
            history.window_complete = true;
            history.done = true;
        }
        worker.reset_inherited();
        worker.publish();
        let before = published(&mut receiver);
        assert!(before.history_complete);
        worker.default_branch = "line-b".into();
        worker.reset_inherited();
        worker.begin_inherited();
        worker.publish();
        let after = published(&mut receiver);
        assert!(
            after.history_complete,
            "a line already on screen stays complete when it becomes the default"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_first_frame_clock_settles_once_for_an_early_and_a_late_parent() {
        fn child(branch: &str) -> serde_json::Value {
            json!({"branchId": branch, "parentBranchId": "main", "branchPoint": 8, "state": "open", "head": 2})
        }
        let directory = json!({
            "defaultBranchId": "child",
            "branches": [
                {"branchId": "main", "state": "open", "head": 8},
                child("child")
            ]
        });
        let parent = json!({
            "events": [
                message(5, "root-first", "first question"),
                applied(6, "root-first"),
                text(7, "root-answer", "the answer"),
            ],
            "through": 8,
            "nextBefore": 5,
            "nextAfter": 7,
        });
        let parent_end = json!({"events": [], "through": 8, "nextAfter": 5});
        let features = [
            "session.create",
            "session.history",
            "session.history.latestTurn",
            "session.input.pending.blockPresence",
            "session.history.detail",
        ];
        let (mut worker, mut receiver, _sent) = crate::session_host::test_worker(&features).await;
        worker.session_id = "s1".into();
        worker.default_branch = "child".into();
        worker.focus = "child".into();
        worker.reset_inherited();
        worker.directory = Some(inherited_directory(directory.clone()));
        worker.discover_branch("child");
        {
            let history = worker.task_history.get_mut("child").unwrap();
            history.done = true;
            history.window_complete = true;
            history.window.through = Some(2);
            history.consumed.insert("root-first".into());
        }
        worker.begin_inherited();
        worker.poll_task_history().await.unwrap();
        tokio::time::advance(Duration::from_millis(500)).await;
        inherited_reply(&mut worker, parent.clone()).await;
        worker.poll_task_history().await.unwrap();
        inherited_reply(&mut worker, parent_end.clone()).await;
        worker.publish();
        let early = published(&mut receiver);
        assert!(early.history_complete);
        assert!(
            early.rows.iter().any(|row| row.text == "first question"),
            "the first frame shows the parent and the child together"
        );

        let (mut worker, mut receiver, _sent) = crate::session_host::test_worker(&features).await;
        worker.session_id = "s1".into();
        worker.default_branch = "child".into();
        worker.focus = "child".into();
        worker.reset_inherited();
        worker.directory = Some(inherited_directory(directory));
        worker.discover_branch("child");
        {
            let history = worker.task_history.get_mut("child").unwrap();
            history.done = true;
            history.window_complete = true;
            history.window.through = Some(2);
            history.consumed.insert("root-first".into());
        }
        worker.begin_inherited();
        worker.poll_task_history().await.unwrap();
        tokio::time::advance(Duration::from_millis(1_100)).await;
        worker.inherited_timed_out();
        worker.publish();
        let held = published(&mut receiver);
        assert!(held.history_complete);
        assert!(!held.rows.iter().any(|row| row.text == "first question"));
        inherited_reply(&mut worker, parent).await;
        worker.end_inherited_round();
        worker.publish();
        let late = published(&mut receiver);
        assert!(late.history_complete, "a late parent page stays complete");
        assert!(late.rows.iter().any(|row| row.text == "first question"));
        worker.earlier("child", false);
        worker.publish();
        let next = published(&mut receiver);
        assert!(
            next.history_complete,
            "the next ancestor round does not take the child back"
        );
    }

    async fn copied_parent(features: &[&str], pages: Vec<serde_json::Value>) -> Option<String> {
        let mut worker = crate::session_host::test_worker_with_history(features, pages)
            .await
            .0;
        worker.session_id = "s1".into();
        worker.default_branch = "child".into();
        worker.focus = "child".into();
        worker.directory = Some(inherited_directory(json!({
            "defaultBranchId": "child",
            "branches": [
                {"branchId": "main", "state": "open", "head": 8},
                {"branchId": "child", "parentBranchId": "main", "branchPoint": 8, "state": "open", "head": 2}
            ]
        })));
        worker.last_assistant_message().await.unwrap()
    }

    #[tokio::test]
    async fn copy_reads_the_parent_reply_when_the_child_has_none() {
        let empty = json!({
            "events": [],
            "through": 2,
            "nextBefore": 1,
            "nextAfter": 2,
        });
        let parent = json!({
            "events": [
                turn_start(1),
                model_start(2, "r1"),
                text(3, "r1", "the parent reply"),
                output_end(4, "r1"),
                turn_end(5),
            ],
            "through": 8,
            "nextBefore": 1,
            "nextAfter": 5,
        });
        assert_eq!(
            copied_parent(
                &crate::session_host::TEST_FEATURES,
                vec![empty.clone(), parent.clone()]
            )
            .await
            .as_deref(),
            Some("the parent reply"),
            "the parent is read before the inventory finishes"
        );
        let own_pages = vec![
            json!({
                "events": [
                    message(6, "q6", "child six"),
                    message(7, "q7", "child seven"),
                    message(8, "q8", "child eight"),
                    message(9, "q9", "child nine"),
                ],
                "through": 10,
                "nextBefore": 5,
                "nextAfter": 9,
            }),
            json!({
                "events": [
                    message(1, "q1", "child one"),
                    message(2, "q2", "child two"),
                    message(3, "q3", "child three"),
                    message(4, "q4", "child four"),
                ],
                "through": 10,
                "nextBefore": 1,
                "nextAfter": 4,
            }),
            parent,
        ];
        assert_eq!(
            copied_parent(&crate::session_host::TEST_FEATURES, own_pages)
                .await
                .as_deref(),
            Some("the parent reply"),
            "the child's own unread pages are crossed first"
        );
        let tail_features = [
            "session.create",
            "session.history",
            "session.history.latestTurn",
            "session.input.pending.blockPresence",
            "session.history.display",
            "session.history.detail",
            "session.history.display.tail",
        ];
        let whole = json!({
            "items": [
                turn_start(1),
                model_start(2, "r1"),
                text(3, "r1", "the whole reply"),
                output_end(4, "r1"),
                turn_end(5),
            ],
            "through": 8,
            "nextBefore": 1,
            "nextAfter": 5,
            "done": true,
        });
        assert_eq!(
            copied_parent(
                &tail_features,
                vec![
                    json!({"items": [], "through": 2, "nextBefore": 1, "nextAfter": 2, "done": true}),
                    whole
                ]
            )
            .await
            .as_deref(),
            Some("the whole reply"),
            "a Tail negotiation falls back to the whole reply"
        );
    }

    #[tokio::test]
    async fn copy_reports_incomplete_history_when_the_directory_lacks_the_parent() {
        let mut worker = crate::session_host::test_worker_with_history(
            &crate::session_host::TEST_FEATURES,
            vec![json!({
                "events": [],
                "through": 2,
                "nextBefore": 1,
                "nextAfter": 2,
            })],
        )
        .await
        .0;
        worker.session_id = "s1".into();
        worker.default_branch = "child".into();
        worker.focus = "child".into();
        worker.directory = Some(inherited_directory(json!({
            "defaultBranchId": "child",
            "branches": [
                {"branchId": "child", "parentBranchId": "main", "branchPoint": 8, "state": "open", "head": 2}
            ]
        })));
        let error = worker.last_assistant_message().await.unwrap_err();
        assert!(
            error.to_string().contains("incomplete"),
            "a missing parent is not reported as no reply: {error}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn copy_times_out_waiting_for_the_parent_and_keeps_the_connection() {
        let (mut worker, _receiver, sent) = crate::session_host::test_worker_with_history(
            &crate::session_host::TEST_FEATURES,
            vec![json!({
                "events": [],
                "through": 2,
                "nextBefore": 1,
                "nextAfter": 2,
            })],
        )
        .await;
        worker.session_id = "s1".into();
        worker.default_branch = "child".into();
        worker.focus = "child".into();
        worker.reset_inherited();
        worker.directory = Some(inherited_directory(json!({
            "defaultBranchId": "child",
            "branches": [
                {"branchId": "main", "state": "open", "head": 8},
                {"branchId": "child", "parentBranchId": "main", "branchPoint": 8, "state": "open", "head": 2}
            ]
        })));
        let error = worker.last_assistant_message().await.unwrap_err();
        assert!(
            error.to_string().contains("timed out"),
            "the parent read is bounded: {error}"
        );
        let late = sent
            .lock()
            .unwrap()
            .iter()
            .find(|request| request["params"]["branchId"] == "main")
            .and_then(|request| request["id"].as_u64())
            .expect("the parent request");
        worker
            .message(Message::Response {
                id: late,
                result: Ok(json!({
                    "events": [
                        turn_start(1),
                        model_start(2, "r1"),
                        text(3, "r1", "a late reply"),
                        output_end(4, "r1"),
                        turn_end(5),
                    ],
                    "through": 8,
                    "nextBefore": 1,
                    "nextAfter": 5,
                })),
            })
            .await
            .unwrap();
        assert!(
            worker.inherited.as_ref().unwrap().rows().next().is_none(),
            "a late reply after the timeout changes nothing"
        );
        worker.discover_branch("other");
        worker.poll_task_history().await.unwrap();
        assert!(
            worker.task_history_request.is_some(),
            "the worker keeps scheduling reads after the timeout"
        );
    }

    #[derive(Clone)]
    struct FakePage {
        branch: String,
        through: u64,
        catch_up: bool,
        value: serde_json::Value,
    }

    #[derive(Clone)]
    enum FakeReply {
        Value(serde_json::Value),
        Error,
    }

    #[derive(Clone)]
    struct FakePlan {
        instance: &'static str,
        attaches: Vec<serde_json::Value>,
        directories: Vec<serde_json::Value>,
        pages: Vec<FakePage>,
        models: Vec<FakeReply>,
        permissions: Vec<serde_json::Value>,
        contexts: Vec<serde_json::Value>,
        hold_context: bool,
        questions: Vec<(u64, Vec<serde_json::Value>)>,
        fail_history: Vec<&'static str>,
        fail_turn: Vec<&'static str>,
        drop_at: Option<(&'static str, usize)>,
        drop_when: Option<fn(&serde_json::Value) -> bool>,
        drop_after_permission_error: bool,
        notices: Vec<serde_json::Value>,
        created: Vec<String>,
        forked: Option<&'static str>,
        outputs: Vec<&'static str>,
        finished_tasks: Vec<(&'static str, serde_json::Value)>,
        finished_delegations: Vec<(&'static str, serde_json::Value)>,
        workflow: Option<serde_json::Value>,
        features: Vec<&'static str>,
        methods: Vec<&'static str>,
        env_default: Option<&'static str>,
        execution: Option<serde_json::Value>,
    }

    impl FakePlan {
        fn new(
            instance: &'static str,
            attach: serde_json::Value,
            directory: serde_json::Value,
        ) -> Self {
            Self {
                instance,
                attaches: vec![attach],
                directories: vec![directory],
                pages: Vec::new(),
                models: Vec::new(),
                permissions: vec![permission_reply("workspace-write")],
                contexts: Vec::new(),
                hold_context: false,
                questions: Vec::new(),
                fail_history: Vec::new(),
                fail_turn: Vec::new(),
                drop_at: None,
                drop_when: None,
                drop_after_permission_error: false,
                notices: Vec::new(),
                created: vec!["line-2".into()],
                forked: None,
                outputs: Vec::new(),
                finished_tasks: Vec::new(),
                finished_delegations: Vec::new(),
                workflow: None,
                features: fake_features(),
                methods: vec![
                    "session.input.pending",
                    "session.turn.get",
                    "session.tool.get",
                ],
                env_default: None,
                execution: None,
            }
        }
    }

    struct FakeDaemon {
        home: tempfile::TempDir,
        endpoint: std::path::PathBuf,
        requests: Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
        connections: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl FakeDaemon {
        async fn start(plans: Vec<FakePlan>) -> Self {
            use std::os::unix::fs::PermissionsExt;

            let home = tempfile::tempdir().unwrap();
            let endpoint = home.path().join("daemon.sock");
            let listener = tokio::net::UnixListener::bind(&endpoint).unwrap();
            std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
            let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
            let recorded = Arc::clone(&requests);
            let connections = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let counted = Arc::clone(&connections);
            tokio::spawn(async move {
                for (index, plan) in plans.into_iter().enumerate() {
                    let Ok((stream, _)) = listener.accept().await else {
                        return;
                    };
                    counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if !serve_plan(stream, index, plan, Arc::clone(&recorded)).await {
                        return;
                    }
                }
            });
            Self {
                home,
                endpoint,
                requests,
                connections,
            }
        }

        fn connections(&self) -> usize {
            self.connections.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn methods(&self) -> Vec<String> {
            self.requests
                .lock()
                .unwrap()
                .iter()
                .filter_map(|request| request["method"].as_str().map(str::to_owned))
                .collect()
        }

        fn clear(&self) {
            self.requests.lock().unwrap().clear();
        }
    }

    async fn serve_plan(
        stream: tokio::net::UnixStream,
        connection: usize,
        mut plan: FakePlan,
        requests: Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
    ) -> bool {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        let mut attaches = plan.attaches.clone();
        let mut directories = plan.directories.clone();
        let mut pages = plan.pages.clone();
        let mut models = plan.models.clone();
        let mut permissions = plan.permissions.clone();
        let mut contexts = plan.contexts.clone();
        let mut seen: std::collections::HashMap<&'static str, usize> =
            std::collections::HashMap::new();
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(request) = serde_json::from_str::<serde_json::Value>(&line) else {
                return true;
            };
            let method = request["method"].as_str().unwrap_or("");
            if method == "hello" {
                let reply = json!({"jsonrpc":"2.0","id":request["id"],"result":{
                    "instanceId":plan.instance,"serverVersion":"test","protocolVersion":4,
                    "features":plan.features.clone(),"daemonProfile":{"kind":"product"}
                }});
                if writer
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .is_err()
                {
                    return true;
                }
                continue;
            }
            if method == "test.drop" {
                return true;
            }
            requests.lock().unwrap().push(json!({
                "method": method,
                "params": request["params"],
                "connection": connection
            }));
            let count = seen.entry(static_method(method)).or_insert(0);
            *count += 1;
            if plan
                .drop_at
                .is_some_and(|(drop, at)| drop == method && at == *count)
                || plan.drop_when.is_some_and(|pred| pred(&request))
            {
                return true;
            }
            let reply = match method {
                "session.attach" => {
                    let reply = if attaches.len() > 1 {
                        attaches.remove(0)
                    } else {
                        attaches.first().cloned().unwrap_or_else(|| json!({}))
                    };
                    let reply = json!({"jsonrpc":"2.0","id":request["id"],"result":reply});
                    if writer
                        .write_all(format!("{reply}\n").as_bytes())
                        .await
                        .is_err()
                    {
                        return true;
                    }
                    for notice in &plan.notices {
                        if writer
                            .write_all(format!("{notice}\n").as_bytes())
                            .await
                            .is_err()
                        {
                            return true;
                        }
                    }
                    continue;
                }
                "session.detach" => json!({}),
                "session.fork" => json!({"sessionId": plan.forked.unwrap_or("s2")}),
                "session.methods" => json!({"methods":plan
                    .methods
                    .iter()
                    .map(|name| json!({"name":name,"mutating":false}))
                    .collect::<Vec<_>>()}),
                "session.branches" => {
                    if directories.len() > 1 {
                        directories.remove(0)
                    } else {
                        directories.first().cloned().unwrap_or_else(|| json!({}))
                    }
                }
                "session.history" | "session.history.display" => {
                    let branch = request["params"]["branchId"].as_str().unwrap_or_default();
                    if plan.fail_history.contains(&branch) {
                        error_reply(
                            request["id"].clone(),
                            "the fake daemon cannot read this branch",
                        )
                    } else {
                        let through = request["params"]["through"].as_u64();
                        let after = request["params"]["after"].as_u64();
                        let catch_up = after.is_some();
                        let index = pages.iter().position(|page| {
                            page.branch == branch
                                && page.catch_up == catch_up
                                && through.is_none_or(|through| page.through == through)
                                && after.is_none_or(|after| page.through >= after)
                        });
                        match index {
                            Some(index) => pages.remove(index).value,
                            None => error_reply(
                                request["id"].clone(),
                                &format!(
                                    "no page for {branch} through {through:?}; left={:?}",
                                    pages
                                        .iter()
                                        .map(|page| (page.branch.as_str(), page.through))
                                        .collect::<Vec<_>>()
                                ),
                            ),
                        }
                    }
                }
                "session.turn.get" => {
                    let branch = request["params"]["branchId"].as_str().unwrap_or_default();
                    if request["params"]["through"].is_null() && plan.fail_turn.contains(&branch) {
                        error_reply(
                            request["id"].clone(),
                            "the fake daemon cannot cut this branch",
                        )
                    } else {
                        let through = request["params"]["through"].as_u64().unwrap_or_else(|| {
                            directories
                                .first()
                                .and_then(|directory| branch_head(directory, branch))
                                .unwrap_or(0)
                        });
                        json!({"branchId":branch,"through":through,"turn":null,"output":null})
                    }
                }
                "session.input.pending" => {
                    let branch = request["params"]["branchId"].as_str().unwrap_or_default();
                    let through = request["params"]["through"].as_u64().unwrap_or(0);
                    json!({"branchId":branch,"through":through,"inputs":[],"next":null})
                }
                "session.permission.get" => {
                    let value = if permissions.len() > 1 {
                        permissions.remove(0)
                    } else {
                        permissions
                            .first()
                            .cloned()
                            .unwrap_or_else(|| permission_reply("read-only"))
                    };
                    match value["error"].as_str() {
                        Some(message) => error_reply(request["id"].clone(), message),
                        None => value,
                    }
                }
                "session.branch_set_default" => {
                    json!({"defaultBranchId":request["params"]["branchId"]})
                }
                "session.branch_create" => {
                    let branch = if plan.created.len() > 1 {
                        plan.created.remove(0)
                    } else {
                        plan.created
                            .first()
                            .cloned()
                            .unwrap_or_else(|| "line-2".into())
                    };
                    json!({
                        "branch":{
                            "branchId":branch,
                            "parentBranchId":request["params"]["parentBranchId"],
                            "branchPoint":request["params"]["at"]
                        },
                        "warnings":[]
                    })
                }
                "session.model.get" => {
                    let reply = if models.len() > 1 {
                        models.remove(0)
                    } else {
                        models.first().cloned().unwrap_or(FakeReply::Error)
                    };
                    match reply {
                        FakeReply::Value(value) => value,
                        FakeReply::Error => error_reply(
                            request["id"].clone(),
                            "the fake daemon cannot read this line's model",
                        ),
                    }
                }
                "session.env.get" => match plan.env_default {
                    Some(default_env) => json!({
                        "envs":[{"target":default_env,"cwd":"/work","online":true}],
                        "defaultEnv":default_env
                    }),
                    None => error_reply(request["id"].clone(), "no environments scripted"),
                },
                "host.execution.backend" => json!({"available":true,"writeOnly":false}),
                "settings.read" => {
                    if request["params"]["source"] == "execution" {
                        plan.execution
                            .clone()
                            .unwrap_or_else(|| json!({"revision":"r1","document":{}}))
                    } else {
                        json!({"jsonrpc":"2.0","id":request["id"],"error":{
                            "code":-32000,"message":"unknown settings source",
                            "data":{"appError":"settings_unknown_source"}
                        }})
                    }
                }
                "session.context.usage" => {
                    if plan.hold_context {
                        continue;
                    }
                    if contexts.len() > 1 {
                        contexts.remove(0)
                    } else {
                        contexts.first().cloned().unwrap_or_else(|| {
                            error_reply(request["id"].clone(), "no context read scripted")
                        })
                    }
                }
                "session.submit" => json!({}),
                "session.exec.output" => {
                    let text = if plan.outputs.len() > 1 {
                        plan.outputs.remove(0)
                    } else {
                        plan.outputs.first().copied().unwrap_or("first\nsecond")
                    };
                    json!({"text":text})
                }
                "session.question.pending" => {
                    let branch = request["params"]["branchId"].as_str().unwrap_or_default();
                    let through = request["params"]["through"].as_u64().unwrap_or(0);
                    let batches: Vec<_> = plan
                        .questions
                        .iter()
                        .filter(|(at, _)| *at == through)
                        .flat_map(|(_, batches)| batches.iter().cloned())
                        .collect();
                    json!({"branchId":branch,"through":through,"batches":batches,"next":null})
                }
                "session.exec.finished" => {
                    let branch = request["params"]["branchId"].as_str().unwrap_or_default();
                    let through = request["params"]["through"].as_u64().unwrap_or(0);
                    let tasks: Vec<_> = plan
                        .finished_tasks
                        .iter()
                        .filter(|(task_branch, _)| *task_branch == branch)
                        .map(|(_, task)| task.clone())
                        .collect();
                    json!({"branchId":branch,"through":through,"tasks":tasks,"next":null})
                }
                "session.collaboration.finished" => {
                    let branch = request["params"]["branchId"].as_str().unwrap_or_default();
                    let through = request["params"]["through"].as_u64().unwrap_or(0);
                    let requests: Vec<_> = plan
                        .finished_delegations
                        .iter()
                        .filter(|(task_branch, _)| *task_branch == branch)
                        .map(|(_, task)| task.clone())
                        .collect();
                    json!({"branchId":branch,"through":through,"requests":requests,"next":null})
                }
                "workflow.status" => {
                    let run = plan
                        .workflow
                        .clone()
                        .unwrap_or_else(|| workflow_run("run-a", "running", 1));
                    if request["params"]["run_id"].is_string() {
                        json!({
                            "run": run,
                            "activities": {"items":[],"next_cursor":null,"total":0}
                        })
                    } else {
                        json!({"runs":[run]})
                    }
                }
                _ => error_reply(request["id"].clone(), "unsupported method"),
            };
            let frame = if reply.get("jsonrpc").is_some() {
                reply
            } else {
                json!({"jsonrpc":"2.0","id":request["id"],"result":reply})
            };
            if writer
                .write_all(format!("{frame}\n").as_bytes())
                .await
                .is_err()
            {
                return true;
            }
            if plan.drop_after_permission_error
                && method == "session.permission.get"
                && frame.get("error").is_some()
            {
                return true;
            }
        }
        true
    }

    fn static_method(method: &str) -> &'static str {
        match method {
            "session.attach" => "session.attach",
            "session.branches" => "session.branches",
            "session.permission.get" => "session.permission.get",
            "session.history" => "session.history",
            "session.history.display" => "session.history.display",
            "session.model.get" => "session.model.get",
            _ => "other",
        }
    }

    fn error_reply(id: serde_json::Value, message: &str) -> serde_json::Value {
        json!({"jsonrpc":"2.0","id":id,"error":{"code":-32603,"message":message}})
    }

    fn fake_features() -> Vec<&'static str> {
        vec![
            "session.create",
            "session.branches",
            "session.history",
            "session.history.latestTurn",
            "session.input.pending.blockPresence",
            "session.methods",
            "session.permission.get",
            "session.permission.update",
            "session.model.get",
            "session.tool.get",
        ]
    }

    fn attached(sequence: u64, default: &str, cursor: u64) -> serde_json::Value {
        json!({
            "sequence":sequence,
            "defaultBranch":{"branchId":default,"sequence":cursor},
            "model":{"providerId":"test","modelId":"main-model"},
            "cwd":"/tmp"
        })
    }

    fn directory(default: &str, branches: Vec<serde_json::Value>) -> serde_json::Value {
        json!({"defaultBranchId":default,"branches":branches})
    }

    fn branch(id: &str, parent: Option<&str>, point: Option<u64>, head: u64) -> serde_json::Value {
        json!({
            "branchId":id,
            "parentBranchId":parent,
            "branchPoint":point,
            "state":"open",
            "head":head,
            "purpose":null,
            "cutMessages":null,
            "end":null,
            "title":null
        })
    }

    fn branch_head(directory: &serde_json::Value, branch: &str) -> Option<u64> {
        directory["branches"]
            .as_array()?
            .iter()
            .find(|entry| entry["branchId"] == branch)?["head"]
            .as_u64()
    }

    fn page(through: u64, events: Vec<serde_json::Value>) -> serde_json::Value {
        json!({"events":events,"through":through,"nextBefore":1,"nextAfter":through,"done":true})
    }

    fn display_page(
        through: u64,
        next_before: Option<u64>,
        items: Vec<serde_json::Value>,
    ) -> serde_json::Value {
        json!({"items":items,"through":through,"nextBefore":next_before,"nextAfter":through,"done":true})
    }

    fn assert_ordered(texts: &[String], expected: &[&str]) {
        assert_eq!(
            texts.iter().map(String::as_str).collect::<Vec<_>>(),
            expected
        );
    }

    fn with_display(mut plan: FakePlan) -> FakePlan {
        plan.features.extend([
            "session.history.display",
            "session.history.detail",
            "session.history.display.transcript",
        ]);
        plan
    }

    fn caught_up(branch: &str, through: u64) -> FakePage {
        FakePage {
            branch: branch.into(),
            through,
            catch_up: true,
            value: page(through, Vec::new()),
        }
    }

    fn display_caught_up(branch: &str, through: u64) -> FakePage {
        FakePage {
            branch: branch.into(),
            through,
            catch_up: true,
            value: display_page(through, None, Vec::new()),
        }
    }

    fn permission_reply(preset: &str) -> serde_json::Value {
        json!({"version":1,"policy":{"preset":preset,"allowedTools":[],"disallowedTools":[]}})
    }

    fn workflow_run(run_id: &str, state: &str, event_sequence: u64) -> serde_json::Value {
        json!({
            "run_id": run_id,
            "name": "nightly-check",
            "state": state,
            "cwd": "/work",
            "created_at": "2026-10-26T10:00:00.000Z",
            "updated_at": "2026-10-26T10:01:00.000Z",
            "ended_at": null,
            "event_sequence": event_sequence,
            "report": {"state": "none"},
            "result": null,
            "error": null,
        })
    }

    fn model_reply(branch: &str, through: u64, model: &str) -> serde_json::Value {
        json!({
            "branchId":branch,
            "through":through,
            "configuration":{"model":{"providerId":"test","modelId":model}}
        })
    }

    fn approval_notice(request: &str) -> serde_json::Value {
        json!({
            "jsonrpc":"2.0","method":"approval.request",
            "params":{
                "sessionId":"s1","branchId":"line-2","requestId":request,
                "call":{"name":"shell","input":{"command":"ls"}},
                "reason":"needs approval"
            }
        })
    }

    fn live_text(sequence: u64, delta: &str) -> serde_json::Value {
        live_text_on("line-2", sequence, delta)
    }

    fn live_text_on(branch: &str, sequence: u64, delta: &str) -> serde_json::Value {
        live_event(branch, text(sequence, "r-live", delta))
    }

    fn live_event(branch: &str, event: serde_json::Value) -> serde_json::Value {
        json!({
            "jsonrpc":"2.0","method":"session.event",
            "params":{"sessionId":"s1","branchId":branch,"event":event}
        })
    }
    fn question_call(sequence: u64, request: &str, call: &str) -> serde_json::Value {
        json!({
            "id": format!("call-{sequence}"),
            "sequence": sequence,
            "create_at": 2000,
            "type": "step",
            "name": "tool-call",
            "data": {
                "turn_id": "t2",
                "request_id": request,
                "calls": [{
                    "id": call,
                    "name": "ask_user",
                    "input": {"questions": [{
                        "id": "q1",
                        "question": "Pick one",
                        "options": [{"label": "A"}, {"label": "B"}]
                    }]}
                }]
            }
        })
    }

    fn question_result(
        sequence: u64,
        request: &str,
        call: &str,
        call_event: &str,
        text: &str,
    ) -> serde_json::Value {
        json!({
            "id": format!("result-{sequence}"),
            "sequence": sequence,
            "create_at": 2000,
            "type": "step",
            "name": "tool-result",
            "data": {
                "turn_id": "t2",
                "request_id": request,
                "call_event_id": call_event,
                "results": [{"call_id": call, "result": {"content": text}}]
            }
        })
    }

    fn question_batch(sequence: u64, request: &str, call: &str) -> serde_json::Value {
        json!({
            "eventId": format!("call-{sequence}"),
            "sequence": sequence,
            "requestId": request,
            "calls": [{
                "id": call,
                "name": "ask_user",
                "input": {"questions": [{
                    "id": "q1",
                    "question": "Pick one",
                    "options": [{"label": "A"}, {"label": "B"}]
                }]}
            }]
        })
    }

    struct FakeSetup {
        worker: Worker,
        receiver: std::sync::mpsc::Receiver<Update>,
        daemon: FakeDaemon,
        commands: tokio::sync::mpsc::UnboundedReceiver<Command>,
        _command: tokio::sync::mpsc::UnboundedSender<Command>,
        preparation: tokio::task::JoinSet<Update>,
    }

    async fn fake_setup(plans: Vec<FakePlan>) -> FakeSetup {
        use rutis::host::CtxHost;

        let daemon = FakeDaemon::start(plans).await;
        let options = Options::parse(
            [
                "--home".into(),
                daemon.home.path().to_str().unwrap().to_owned(),
            ]
            .into_iter(),
        )
        .unwrap();
        let client = Client::connect(&dim_client::ConnectionConfig {
            endpoint: daemon.endpoint.clone(),
            server: dim_client::Server {
                program: std::env::current_exe().unwrap(),
                embedded: false,
            },
            profile: None,
            client_kind: "cli",
            client_name: "dim-cli-test",
            protocol_version: 4,
        })
        .await
        .unwrap();
        let (updates, receiver) = mpsc::channel();
        let worker = Worker::new(options, client, updates, rutis::Ctx::root().unwrap());
        let (command, commands) = tokio::sync::mpsc::unbounded_channel();
        FakeSetup {
            worker,
            receiver,
            daemon,
            commands,
            _command: command,
            preparation: tokio::task::JoinSet::new(),
        }
    }

    impl FakeSetup {
        async fn attach(&mut self) {
            self.worker
                .attach("s1".into(), SwitchKind::Resumed, false)
                .await
                .unwrap();
            self.drive().await;
        }

        async fn drive(&mut self) -> Vec<Update> {
            let mut updates = Vec::new();
            for _ in 0..2000 {
                while let Ok(update) = self.receiver.try_recv() {
                    updates.push(update);
                }
                if let Err(error) = self.worker.poll_task_history().await {
                    if !client::is_reconnectable_error(&error) {
                        panic!("history read failed: {error}");
                    }
                    self.recover(error).await;
                    continue;
                }
                self.worker.poll_workflow().await;
                let waiting = self.worker.task_history_request.is_some()
                    || self.worker.workflow.request.is_some()
                    || self.worker.directory_request.is_some()
                    || !self.worker.opening_reads.is_empty()
                    || self.worker.inherited.as_ref().is_some_and(|inherited| {
                        inherited.request.is_some() || inherited.tool_request.is_some()
                    });
                if !waiting {
                    if self.worker.task_history_queue.is_empty() {
                        break;
                    }
                    continue;
                }
                let message = match tokio::time::timeout(
                    Duration::from_secs(10),
                    self.worker.client.next(),
                )
                .await
                {
                    Ok(Ok(message)) => message,
                    Ok(Err(error)) => {
                        if !client::is_reconnectable_error(&error) {
                            panic!("connection failed: {error}");
                        }
                        self.recover(error).await;
                        continue;
                    }
                    Err(_) => panic!(
                        "the fake daemon did not answer; requests={:?} queue={:?} history={:?} opening={} inherited={:?}",
                        self.daemon.methods(),
                        self.worker.task_history_queue,
                        self.worker
                            .task_history_request
                            .as_ref()
                            .map(|request| request.branch_id.clone()),
                        self.worker.opening_reads.len(),
                        self.worker
                            .inherited
                            .as_ref()
                            .map(|inherited| inherited.request.is_some())
                    ),
                };
                if let Err(error) = self.worker.message(message).await {
                    if !client::is_reconnectable_error(&error) {
                        panic!(
                            "the notice failed: {error}; requests={:?} queue={:?} default={}",
                            self.daemon.methods(),
                            self.worker.task_history_queue,
                            self.worker.default_branch
                        );
                    }
                    self.recover(error).await;
                }
            }
            self.worker.publish();
            while let Ok(update) = self.receiver.try_recv() {
                updates.push(update);
            }
            updates
        }

        async fn recover(&mut self, error: crate::Error) {
            match self
                .worker
                .recover_or_fail(error, &mut self.commands, &mut self.preparation)
                .await
            {
                ReconnectOutcome::Restored => {}
                ReconnectOutcome::Exited => panic!("the reconnect loop exited"),
                ReconnectOutcome::Failed(error) => panic!("the reconnect failed: {error}"),
            }
        }

        async fn recover_closed(&mut self) {
            let error = tokio::time::timeout(Duration::from_secs(5), self.worker.client.next())
                .await
                .expect("the daemon closed the connection")
                .expect_err("the connection is closed");
            assert!(client::is_reconnectable_error(&error));
            self.recover(error).await;
        }

        async fn output_text(&mut self) -> String {
            self.worker.poll_task_output().await.unwrap();
            let message = self.worker.client.next().await.unwrap();
            self.worker.message(message).await.unwrap();
            let mut text = None;
            while let Ok(update) = self.receiver.try_recv() {
                if let Update::TaskOutput { text: value, .. } = update {
                    text = Some(value.unwrap_or_default());
                }
            }
            text.unwrap_or_default()
        }

        async fn disconnect(&mut self) {
            self.worker
                .client
                .send("test.drop", json!({}))
                .await
                .unwrap();
            let error = loop {
                match self.worker.client.next().await {
                    Ok(message) => self.worker.message(message).await.unwrap(),
                    Err(error) => break error,
                }
            };
            assert!(
                client::is_reconnectable_error(&error),
                "the fake daemon closed the connection"
            );
            self.recover(error).await;
        }

        fn last_snapshot(&self, updates: &[Update]) -> ViewSnapshot {
            updates
                .iter()
                .rev()
                .find_map(|update| match update {
                    Update::Snapshot(snapshot) => Some((**snapshot).clone()),
                    _ => None,
                })
                .expect("a published snapshot")
        }

        fn submits(&self) -> Vec<serde_json::Value> {
            self.daemon
                .requests
                .lock()
                .unwrap()
                .iter()
                .filter(|request| request["method"] == "session.submit")
                .cloned()
                .collect()
        }
    }

    fn reconnect_directory(default: &str) -> serde_json::Value {
        directory(
            default,
            vec![
                branch("main", None, None, 6),
                branch("line-1", Some("main"), Some(2), 5),
                branch("line-2", Some("main"), Some(6), 10),
            ],
        )
    }

    fn line_one_page() -> serde_json::Value {
        page(
            5,
            vec![
                message(3, "a-only", "A only"),
                applied(4, "a-only"),
                consumed(5, "parent-q"),
            ],
        )
    }

    fn line_two_page() -> serde_json::Value {
        page(
            10,
            vec![
                consumed(7, "parent-q"),
                consumed(8, "b-parent"),
                message(9, "b-only", "B only"),
                applied(10, "b-only"),
            ],
        )
    }

    fn parent_page() -> serde_json::Value {
        page(
            2,
            vec![
                message(1, "parent-q", "shared parent"),
                applied(2, "parent-q"),
            ],
        )
    }

    fn line_two_parent_page() -> serde_json::Value {
        page(
            6,
            vec![
                message(1, "parent-q", "shared parent"),
                applied(2, "parent-q"),
                message(3, "b-parent", "B parent"),
                applied(4, "b-parent"),
                message(5, "main-extra", "Main extra"),
                applied(6, "main-extra"),
            ],
        )
    }

    fn with_remote_env(mut plan: FakePlan, default_env: &'static str) -> FakePlan {
        plan.features
            .extend(["settings.read", "settings.update", "host.execution.backend"]);
        plan.methods.push("session.env.get");
        plan.env_default = Some(default_env);
        plan.execution = Some(json!({
            "revision":"r-env",
            "document":{"sandbox":false,"network":true}
        }));
        plan
    }

    #[tokio::test]
    async fn reconnect_retries_across_directory_and_ui_open_drops_and_follows_new_default() {
        let mut first = FakePlan::new(
            "instance-1",
            attached(5, "line-1", 5),
            reconnect_directory("line-1"),
        );
        first.pages = vec![
            FakePage {
                branch: "line-1".into(),
                through: 5,
                catch_up: false,
                value: line_one_page(),
            },
            FakePage {
                branch: "main".into(),
                through: 2,
                catch_up: false,
                value: parent_page(),
            },
        ];
        first.models = vec![FakeReply::Value(model_reply("line-1", 5, "model-a"))];

        let mut directory_drop = FakePlan::new(
            "instance-2",
            attached(10, "line-2", 10),
            reconnect_directory("line-2"),
        );
        directory_drop.drop_at = Some(("session.branches", 1));

        let mut permission_drop = FakePlan::new(
            "instance-2",
            attached(10, "line-2", 10),
            reconnect_directory("line-2"),
        );
        permission_drop.drop_at = Some(("session.permission.get", 1));
        permission_drop.notices = vec![
            approval_notice("approval-live"),
            live_text(11, "live answer"),
        ];
        permission_drop.pages = vec![
            caught_up("main", 6),
            caught_up("line-1", 5),
            caught_up("line-2", 11),
            FakePage {
                branch: "line-2".into(),
                through: 10,
                catch_up: false,
                value: line_two_page(),
            },
            FakePage {
                branch: "main".into(),
                through: 6,
                catch_up: false,
                value: line_two_parent_page(),
            },
        ];
        permission_drop.models = vec![FakeReply::Value(model_reply("line-2", 10, "model-b"))];
        permission_drop.permissions = vec![permission_reply("read-only")];

        let mut recovered = FakePlan::new(
            "instance-2",
            attached(10, "line-2", 10),
            reconnect_directory("line-2"),
        );
        recovered.notices = vec![
            approval_notice("approval-live"),
            live_text(11, "live answer"),
        ];
        recovered.pages = vec![
            caught_up("main", 6),
            caught_up("line-1", 5),
            FakePage {
                branch: "line-2".into(),
                through: 11,
                catch_up: true,
                value: page(11, vec![text(11, "r-live", "live answer")]),
            },
            FakePage {
                branch: "line-2".into(),
                through: 11,
                catch_up: false,
                value: page(
                    11,
                    vec![
                        consumed(7, "parent-q"),
                        consumed(8, "b-parent"),
                        message(9, "b-only", "B only"),
                        applied(10, "b-only"),
                        text(11, "r-live", "live answer"),
                    ],
                ),
            },
            FakePage {
                branch: "main".into(),
                through: 6,
                catch_up: false,
                value: line_two_parent_page(),
            },
            FakePage {
                branch: "line-1".into(),
                through: 5,
                catch_up: false,
                value: line_one_page(),
            },
        ];
        recovered.models = vec![FakeReply::Value(model_reply("line-2", 10, "model-b"))];
        recovered.permissions = vec![permission_reply("read-only")];

        let mut setup = fake_setup(vec![
            with_remote_env(first, "local"),
            with_remote_env(directory_drop, "remote-b"),
            with_remote_env(permission_drop, "remote-b"),
            with_remote_env(recovered, "remote-b"),
        ])
        .await;
        setup.attach().await;
        let updates = setup.drive().await;
        let initial = setup.last_snapshot(&updates);
        assert!(
            !setup.worker.cursors.is_empty(),
            "cursors: {:?}",
            setup.worker.cursors
        );
        assert_eq!(initial.focus, "line-1");
        let initial_texts: Vec<String> = initial.rows.iter().map(|row| row.text.clone()).collect();
        assert_ordered(&initial_texts, &["shared parent", "A only"]);

        setup.disconnect().await;
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        let texts: Vec<String> = snapshot.rows.iter().map(|row| row.text.clone()).collect();
        assert_eq!(
            snapshot.focus,
            "line-2",
            "following={} default={} requests={:?}",
            setup.worker.following_default,
            setup.worker.default_branch,
            setup.daemon.methods()
        );
        assert_eq!(snapshot.default_branch_id, "line-2");
        assert_ordered(
            &texts,
            &["shared parent", "B parent", "B only", "live answer"],
        );
        assert!(
            snapshot
                .approvals
                .iter()
                .any(|approval| approval.request_id == "approval-live"),
            "the approval pushed between attach and the directory survives"
        );
        assert_eq!(snapshot.task_history_loading, 0);
        assert!(
            updates.iter().any(|update| matches!(
                update,
                Update::Permissions(Ok(policy))
                    if policy.preset == dim_agent_types::PermissionPreset::ReadOnly
            )),
            "the followed default's permission is read"
        );
        assert!(
            updates.iter().any(|update| matches!(
                update,
                Update::Ready(configuration) if configuration.model_id == "model-b"
            )),
            "the followed default's model is adopted"
        );
        assert!(
            updates.iter().any(|update| matches!(
                update,
                Update::SessionEnvironments(Some(envs)) if envs.default_env == "remote-b"
            )),
            "the followed default refreshes the execution environment"
        );
        assert!(
            updates.iter().any(|update| matches!(
                update,
                Update::Isolation(Ok(snapshot)) if !snapshot.sandbox && snapshot.network
            )),
            "the followed default refreshes the isolation settings"
        );
        assert!(
            updates.iter().any(|update| matches!(
                update,
                Update::Reconnected {
                    same_instance: false,
                    interrupted: false
                }
            )),
            "following the new default is not an interrupted turn"
        );

        setup.worker.submit("next".into(), "queue").await;
        let submitted = setup.submits();
        let submitted = submitted.last().expect("the next message is sent");
        assert_eq!(submitted["params"]["branchId"], json!("line-2"));

        setup
            .worker
            .command(Command::FocusLine("line-1".into()))
            .await
            .unwrap();
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        assert_eq!(snapshot.focus, "line-1");
        assert!(snapshot.rows.iter().any(|row| row.text == "A only"));
        assert_eq!(snapshot.task_history_loading, 0);

        let revision = setup.worker.focus_reset_revision;
        setup
            .worker
            .task_event("line-1", create_failed(400, "line-1"));
        assert_eq!(setup.worker.focus, "main");
        assert!(
            setup.worker.focus_reset_revision > revision,
            "a failed line creation that moves the focus resets the draft"
        );
    }

    fn lagged() -> Message {
        Message::Notice {
            method: "session.lagged".into(),
            params: json!({"sessionId":"s1"}),
        }
    }

    #[tokio::test]
    async fn lagged_follows_new_default_and_survives_directory_drop() {
        let mut first = FakePlan::new(
            "instance-1",
            attached(5, "line-1", 5),
            reconnect_directory("line-1"),
        );
        first.attaches = vec![
            attached(5, "line-1", 5),
            attached(10, "line-2", 10),
            attached(5, "line-1", 5),
        ];
        first.directories = vec![
            reconnect_directory("line-1"),
            reconnect_directory("line-2"),
            reconnect_directory("line-1"),
        ];
        first.pages = vec![
            FakePage {
                branch: "line-1".into(),
                through: 5,
                catch_up: false,
                value: line_one_page(),
            },
            FakePage {
                branch: "main".into(),
                through: 2,
                catch_up: false,
                value: parent_page(),
            },
            FakePage {
                branch: "line-2".into(),
                through: 10,
                catch_up: false,
                value: line_two_page(),
            },
            FakePage {
                branch: "main".into(),
                through: 6,
                catch_up: false,
                value: line_two_parent_page(),
            },
            FakePage {
                branch: "line-1".into(),
                through: 5,
                catch_up: false,
                value: line_one_page(),
            },
            FakePage {
                branch: "main".into(),
                through: 2,
                catch_up: false,
                value: parent_page(),
            },
        ];
        first.models = vec![
            FakeReply::Value(model_reply("line-1", 5, "model-a")),
            FakeReply::Value(model_reply("line-2", 10, "model-b")),
            FakeReply::Value(model_reply("line-1", 5, "model-a")),
        ];
        first.permissions = vec![
            permission_reply("workspace-write"),
            permission_reply("read-only"),
            permission_reply("workspace-write"),
        ];
        first.drop_at = Some(("session.branches", 2));

        let mut second = FakePlan::new(
            "instance-1",
            attached(10, "line-2", 10),
            reconnect_directory("line-2"),
        );
        second.attaches = vec![attached(10, "line-2", 10), attached(5, "line-1", 5)];
        second.directories = vec![reconnect_directory("line-2"), reconnect_directory("line-1")];
        second.pages = vec![
            caught_up("line-1", 5),
            caught_up("line-2", 10),
            caught_up("main", 6),
            FakePage {
                branch: "line-2".into(),
                through: 10,
                catch_up: false,
                value: line_two_page(),
            },
            FakePage {
                branch: "main".into(),
                through: 6,
                catch_up: false,
                value: line_two_parent_page(),
            },
            FakePage {
                branch: "line-1".into(),
                through: 5,
                catch_up: false,
                value: line_one_page(),
            },
            FakePage {
                branch: "main".into(),
                through: 2,
                catch_up: false,
                value: parent_page(),
            },
        ];
        second.models = vec![
            FakeReply::Value(model_reply("line-2", 10, "model-b")),
            FakeReply::Value(model_reply("line-1", 5, "model-a")),
        ];
        second.permissions = vec![
            permission_reply("read-only"),
            permission_reply("workspace-write"),
        ];

        let mut setup = fake_setup(vec![first, second]).await;
        setup.attach().await;

        let error = setup.worker.message(lagged()).await.unwrap_err();
        assert!(client::is_reconnectable_error(&error));
        setup.recover(error).await;
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        let texts: Vec<String> = snapshot.rows.iter().map(|row| row.text.clone()).collect();
        assert_eq!(snapshot.focus, "line-2", "rows: {texts:?}");
        assert_ordered(&texts, &["shared parent", "B parent", "B only"]);
        let attaches = setup
            .daemon
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request["connection"] == 1)
            .filter(|request| request["method"] == "session.attach")
            .count();
        assert_eq!(attaches, 1, "the reconnect attaches once");
        let caught_up_read = setup.daemon.requests.lock().unwrap().iter().any(|request| {
            request["connection"] == 1
                && request["method"] == "session.history"
                && request["params"]["branchId"] == "line-1"
                && request["params"]["after"] == 5
        });
        assert!(caught_up_read, "line-1 catches up by position");
        setup.worker.submit("next".into(), "queue").await;
        assert_eq!(
            setup.submits().last().unwrap()["params"]["branchId"],
            json!("line-2")
        );

        setup.worker.message(lagged()).await.unwrap();
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        let texts: Vec<String> = snapshot.rows.iter().map(|row| row.text.clone()).collect();
        assert_eq!(snapshot.focus, "line-1", "rows: {texts:?}");
        assert_ordered(&texts, &["shared parent", "A only"]);
        setup.worker.submit("again".into(), "queue").await;
        assert_eq!(
            setup.submits().last().unwrap()["params"]["branchId"],
            json!("line-1")
        );
    }

    #[tokio::test]
    async fn catch_up_error_falls_back_to_resync_and_follows_default() {
        let mut first = FakePlan::new(
            "instance-1",
            attached(5, "line-1", 5),
            reconnect_directory("line-1"),
        );
        first.fail_turn = vec!["main"];
        first.pages = vec![
            FakePage {
                branch: "line-1".into(),
                through: 5,
                catch_up: false,
                value: line_one_page(),
            },
            FakePage {
                branch: "main".into(),
                through: 2,
                catch_up: false,
                value: parent_page(),
            },
        ];
        first.models = vec![FakeReply::Value(model_reply("line-1", 5, "model-a"))];

        let mut second = FakePlan::new(
            "instance-2",
            attached(5, "line-1", 5),
            reconnect_directory("line-1"),
        );
        second.attaches = vec![attached(5, "line-1", 5), attached(10, "line-2", 10)];
        second.directories = vec![reconnect_directory("line-1"), reconnect_directory("line-2")];
        second.fail_history = vec!["line-1"];
        second.pages = vec![
            caught_up("line-2", 10),
            FakePage {
                branch: "line-2".into(),
                through: 10,
                catch_up: false,
                value: line_two_page(),
            },
            FakePage {
                branch: "main".into(),
                through: 6,
                catch_up: false,
                value: line_two_parent_page(),
            },
        ];
        second.models = vec![FakeReply::Value(model_reply("line-2", 10, "model-b"))];
        second.permissions = vec![permission_reply("read-only")];

        let mut setup = fake_setup(vec![first, second]).await;
        setup.attach().await;
        assert!(!setup.worker.cursors.contains_key("main"));
        assert_eq!(setup.worker.cursors.get("line-1"), Some(&5));

        setup.disconnect().await;
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        let texts: Vec<String> = snapshot.rows.iter().map(|row| row.text.clone()).collect();
        assert_eq!(snapshot.focus, "line-2", "rows: {texts:?}");
        assert_ordered(&texts, &["shared parent", "B parent", "B only"]);
        let methods = setup.daemon.methods();
        assert!(
            methods
                .iter()
                .filter(|method| *method == "session.attach")
                .count()
                >= 2,
            "the catch-up error resyncs while reconnecting: {methods:?}"
        );
        setup.worker.submit("next".into(), "queue").await;
        assert_eq!(
            setup.submits().last().unwrap()["params"]["branchId"],
            json!("line-2")
        );
    }

    fn main_page(through: u64, with_new: bool) -> serde_json::Value {
        let mut events = vec![
            message(1, "old-q", "old question"),
            applied(2, "old-q"),
            message(3, "mid-q", "middle question"),
            applied(4, "mid-q"),
            message(5, "more-q", "more question"),
            applied(6, "more-q"),
        ];
        if with_new {
            events.push(message(7, "new-q", "new question"));
            events.push(applied(8, "new-q"));
            events.push(text(9, "new-a", "new answer"));
        }
        page(through, events)
    }

    #[tokio::test]
    async fn reconnect_between_main_and_child_loads_complete_ordered_body() {
        let mut child = FakePlan::new(
            "instance-1",
            attached(5, "line-1", 5),
            reconnect_directory("line-1"),
        );
        child.pages = vec![
            FakePage {
                branch: "line-1".into(),
                through: 5,
                catch_up: false,
                value: line_one_page(),
            },
            FakePage {
                branch: "main".into(),
                through: 2,
                catch_up: false,
                value: parent_page(),
            },
        ];
        child.models = vec![FakeReply::Value(model_reply("line-1", 5, "model-a"))];

        let mut root = FakePlan::new(
            "instance-2",
            attached(9, "main", 9),
            reconnect_directory("main"),
        );
        root.pages = vec![
            caught_up("main", 9),
            caught_up("line-1", 5),
            caught_up("line-2", 10),
            FakePage {
                branch: "main".into(),
                through: 9,
                catch_up: false,
                value: main_page(9, true),
            },
        ];
        root.permissions = vec![permission_reply("workspace-write")];
        root.notices = vec![live_text_on("main", 10, "late answer")];

        let mut setup = fake_setup(vec![child, root]).await;
        setup.attach().await;
        assert_eq!(setup.worker.cursors.get("main"), Some(&6));
        setup.disconnect().await;
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        let texts: Vec<String> = snapshot.rows.iter().map(|row| row.text.clone()).collect();
        assert_eq!(snapshot.focus, "main", "rows: {texts:?}");
        assert!(setup.worker.inherited.is_none());
        for expected in [
            "old question",
            "middle question",
            "more question",
            "new question",
            "new answer",
            "late answer",
        ] {
            assert_eq!(
                texts
                    .iter()
                    .filter(|text| text.as_str() == expected)
                    .count(),
                1,
                "{expected} appears once: {texts:?}"
            );
        }
        let positions: Vec<usize> = [
            "old question",
            "middle question",
            "more question",
            "new question",
            "new answer",
            "late answer",
        ]
        .iter()
        .map(|expected| texts.iter().position(|text| text == expected).unwrap())
        .collect();
        assert!(positions.windows(2).all(|window| window[0] < window[1]));
        assert!(
            !texts.iter().any(|text| text == "A only"),
            "no rows of the old focus: {texts:?}"
        );
        assert_eq!(snapshot.earlier, Earlier::AtStart);
        assert!(
            updates.iter().any(|update| matches!(
                update,
                Update::Ready(configuration) if configuration.model_id == "main-model"
            )),
            "the root default reuses the attached model"
        );
        setup.worker.submit("next".into(), "queue").await;
        assert_eq!(
            setup.submits().last().unwrap()["params"]["branchId"],
            json!("main")
        );

        let mut root = FakePlan::new(
            "instance-1",
            attached(6, "main", 6),
            reconnect_directory("main"),
        );
        root.pages = vec![FakePage {
            branch: "main".into(),
            through: 6,
            catch_up: false,
            value: main_page(6, false),
        }];
        let mut followed = FakePlan::new(
            "instance-2",
            attached(10, "line-2", 10),
            reconnect_directory("line-2"),
        );
        followed.pages = vec![
            caught_up("main", 6),
            caught_up("line-1", 5),
            caught_up("line-2", 10),
            FakePage {
                branch: "line-2".into(),
                through: 10,
                catch_up: false,
                value: line_two_page(),
            },
            FakePage {
                branch: "main".into(),
                through: 6,
                catch_up: false,
                value: line_two_parent_page(),
            },
        ];
        followed.models = vec![FakeReply::Value(model_reply("line-2", 10, "model-b"))];
        followed.permissions = vec![permission_reply("read-only")];

        let mut setup = fake_setup(vec![root, followed]).await;
        setup.attach().await;
        setup.disconnect().await;
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        let texts: Vec<String> = snapshot.rows.iter().map(|row| row.text.clone()).collect();
        assert_eq!(snapshot.focus, "line-2", "rows: {texts:?}");
        assert_eq!(
            texts,
            vec!["shared parent", "B parent", "B only"],
            "rows={:#?} requests={:?}",
            snapshot.rows,
            setup.daemon.requests.lock().unwrap()
        );
        assert_eq!(
            setup
                .daemon
                .requests
                .lock()
                .unwrap()
                .iter()
                .filter(|request| request["connection"] == 1)
                .filter(|request| request["method"] == "session.attach")
                .count(),
            1,
            "the reconnect attaches once"
        );
        setup.worker.submit("next".into(), "queue").await;
        assert_eq!(
            setup.submits().last().unwrap()["params"]["branchId"],
            json!("line-2")
        );
    }

    fn manual_directory(default: &str) -> serde_json::Value {
        directory(
            default,
            vec![
                branch("main", None, None, 6),
                branch("line-1", Some("main"), Some(2), 5),
                branch("line-2", Some("main"), Some(6), 10),
                branch("line-3", Some("main"), Some(2), 4),
            ],
        )
    }

    fn line_three_page() -> serde_json::Value {
        page(
            4,
            vec![message(3, "c-only", "C only"), applied(4, "c-only")],
        )
    }

    #[tokio::test]
    async fn manual_focus_stays_put_while_default_model_refreshes_and_recovers_after_failure() {
        let mut first = FakePlan::new(
            "instance-1",
            attached(5, "line-1", 5),
            manual_directory("line-1"),
        );
        first.pages = vec![
            FakePage {
                branch: "line-1".into(),
                through: 5,
                catch_up: false,
                value: line_one_page(),
            },
            FakePage {
                branch: "main".into(),
                through: 2,
                catch_up: false,
                value: parent_page(),
            },
            FakePage {
                branch: "line-3".into(),
                through: 4,
                catch_up: false,
                value: line_three_page(),
            },
        ];
        first.models = vec![FakeReply::Value(model_reply("line-1", 5, "model-a"))];

        let mut failed = FakePlan::new(
            "instance-2",
            attached(10, "line-2", 10),
            manual_directory("line-2"),
        );
        failed.pages = vec![
            caught_up("main", 6),
            caught_up("line-1", 5),
            caught_up("line-2", 10),
            caught_up("line-3", 4),
            FakePage {
                branch: "line-2".into(),
                through: 10,
                catch_up: false,
                value: line_two_page(),
            },
            FakePage {
                branch: "main".into(),
                through: 6,
                catch_up: false,
                value: line_two_parent_page(),
            },
        ];
        failed.models = vec![FakeReply::Error];
        failed.permissions = vec![permission_reply("read-only")];

        let mut recovered = FakePlan::new(
            "instance-2",
            attached(10, "line-2", 10),
            manual_directory("line-2"),
        );
        recovered.pages = vec![
            caught_up("main", 6),
            caught_up("line-1", 5),
            caught_up("line-2", 10),
            caught_up("line-3", 4),
        ];
        recovered.models = vec![FakeReply::Value(model_reply("line-2", 10, "model-b"))];
        recovered.permissions = vec![permission_reply("read-only")];

        let mut setup = fake_setup(vec![first, failed, recovered]).await;
        setup.attach().await;
        let before = setup.worker.focus_reset_revision;
        setup
            .worker
            .command(Command::FocusLine("line-3".into()))
            .await
            .unwrap();
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        assert_eq!(snapshot.focus, "line-3");
        assert!(snapshot.rows.iter().any(|row| row.text == "C only"));
        assert!(setup.worker.focus_reset_revision > before);
        assert!(snapshot.focus_reset_revision > before);

        let before = setup.worker.focus_reset_revision;
        setup
            .worker
            .command(Command::FocusLine("missing-line".into()))
            .await
            .unwrap();
        assert_eq!(setup.worker.focus, "line-3");
        assert_eq!(
            setup.worker.focus_reset_revision, before,
            "a refused focus change does not reset the draft"
        );

        setup.disconnect().await;
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        assert_eq!(snapshot.focus, "line-3");
        assert!(
            updates
                .iter()
                .any(|update| matches!(update, Update::NoModel)),
            "the first model read fails"
        );
        assert!(
            !updates.iter().any(|update| matches!(
                update,
                Update::Ready(configuration) if configuration.model_id == "model-b"
            )),
            "the failed model read publishes nothing"
        );

        setup.disconnect().await;
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        assert_eq!(snapshot.focus, "line-3");
        assert!(
            updates.iter().any(|update| matches!(
                update,
                Update::Ready(configuration) if configuration.model_id == "model-b"
            )),
            "the retried model read reaches the screen"
        );
        assert_eq!(
            setup
                .worker
                .line_configurations
                .get("line-2")
                .map(|line| line.sequence),
            Some(10)
        );
        setup.worker.submit("next".into(), "queue").await;
        assert_eq!(
            setup.submits().last().unwrap()["params"]["branchId"],
            json!("line-3")
        );
    }

    fn usage(sequence: u64, prompt: f64, cache: f64) -> serde_json::Value {
        json!({
            "id": format!("usage-{sequence}"), "sequence": sequence, "create_at": 2000,
            "type": "model", "name": "usage",
            "data": {
                "turn_id": "t2", "request_id": "r1",
                "usage": {
                    "promptTokens": prompt,
                    "completionTokens": 20,
                    "totalTokens": prompt + 20.,
                    "cacheReadTokens": cache
                }
            }
        })
    }

    fn context_usage() -> serde_json::Value {
        json!({
            "contextWindow": 200000.,
            "outputTokens": 1000.,
            "thresholdTokens": 160000.,
            "estimatedInputTokens": 50000.,
            "baselineSource": "estimated"
        })
    }

    fn root_window() -> serde_json::Value {
        page(
            6,
            vec![
                message(1, "root-q", "root question"),
                applied(2, "root-q"),
                text(3, "root-a", "root answer"),
                usage(4, 100., 30.),
            ],
        )
    }

    fn root_window_without_usage() -> serde_json::Value {
        page(
            6,
            vec![
                message(1, "root-q", "root question"),
                applied(2, "root-q"),
                text(3, "root-a", "root answer"),
            ],
        )
    }

    #[tokio::test]
    async fn unchanged_default_preserves_parent_and_in_flight_usage_without_extra_reads() {
        let mut first = FakePlan::new(
            "instance-1",
            attached(5, "line-1", 5),
            reconnect_directory("line-1"),
        );
        first.pages = vec![
            FakePage {
                branch: "line-1".into(),
                through: 5,
                catch_up: false,
                value: line_one_page(),
            },
            FakePage {
                branch: "main".into(),
                through: 2,
                catch_up: false,
                value: parent_page(),
            },
        ];
        first.models = vec![FakeReply::Value(model_reply("line-1", 5, "model-a"))];

        let mut unchanged = FakePlan::new(
            "instance-2",
            attached(5, "line-1", 5),
            reconnect_directory("line-1"),
        );
        unchanged.pages = vec![
            caught_up("main", 6),
            caught_up("line-1", 5),
            caught_up("line-2", 10),
        ];
        unchanged.permissions = vec![permission_reply("workspace-write")];

        let mut setup = fake_setup(vec![first, unchanged]).await;
        setup.attach().await;
        let updates = setup.drive().await;
        let initial = setup.last_snapshot(&updates);
        assert!(initial.rows.iter().any(|row| row.text == "shared parent"));
        assert!(initial.rows.iter().any(|row| row.text == "A only"));
        setup
            .worker
            .message(Message::Notice {
                method: "session.state".into(),
                params: json!({"sessionId":"s1","branchId":"line-1","running":true}),
            })
            .await
            .unwrap();

        setup.daemon.clear();
        setup.disconnect().await;
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        assert_eq!(snapshot.focus, "line-1");
        assert!(snapshot.rows.iter().any(|row| row.text == "shared parent"));
        assert!(snapshot.rows.iter().any(|row| row.text == "A only"));
        assert!(
            updates.iter().any(|update| matches!(
                update,
                Update::Reconnected {
                    same_instance: false,
                    interrupted: true
                }
            )),
            "the running turn is reported as interrupted"
        );
        let requests = setup.daemon.requests.lock().unwrap().clone();
        assert!(
            !requests.iter().any(|request| {
                request["method"] == "session.history"
                    && request["params"]["branchId"] == "main"
                    && request["params"]["through"] == 2
            }),
            "the unchanged default does not read its parent again: {requests:?}"
        );
        assert!(
            !requests
                .iter()
                .any(|request| request["method"] == "session.model.get"),
            "the unchanged default keeps its model: {requests:?}"
        );

        let mut root = FakePlan::new(
            "instance-1",
            attached(6, "main", 6),
            directory("main", vec![branch("main", None, None, 6)]),
        );
        root.pages = vec![
            FakePage {
                branch: "main".into(),
                through: 6,
                catch_up: false,
                value: root_window(),
            },
            FakePage {
                branch: "main".into(),
                through: 6,
                catch_up: false,
                value: root_window_without_usage(),
            },
        ];
        root.permissions = vec![permission_reply("workspace-write")];
        root.hold_context = true;

        let mut setup = fake_setup(vec![root]).await;
        setup.attach().await;
        assert!(setup.worker.last_usage.is_some());
        setup.daemon.clear();
        setup.worker.request_context(true, "main").await;
        setup.worker.message(lagged()).await.unwrap();
        assert!(
            setup.worker.context_request.is_some(),
            "the in-flight usage request survives the lagged resync"
        );
        let updates = setup.drive().await;
        let methods: Vec<String> = setup
            .daemon
            .methods()
            .into_iter()
            .filter(|method| method != "session.context.usage")
            .collect();
        assert_eq!(
            setup
                .daemon
                .methods()
                .iter()
                .filter(|method| *method == "session.context.usage")
                .count(),
            1,
            "no extra usage read follows the lagged resync"
        );
        assert_eq!(
            methods,
            vec![
                "session.attach",
                "session.branches",
                "session.history",
                "session.input.pending",
                "session.turn.get",
            ],
            "the unchanged root default keeps the exact request sequence"
        );
        assert!(
            !methods
                .iter()
                .any(|method| method == "session.permission.get"),
            "the unchanged root default asks for no permission"
        );
        assert!(
            !updates
                .iter()
                .any(|update| matches!(update, Update::Ready(_))),
            "the unchanged root default publishes no model"
        );
        let (id, _) = setup.worker.context_request.expect("the usage request");
        let mut reports = Vec::new();
        setup
            .worker
            .message(Message::Response {
                id,
                result: Ok(context_usage()),
            })
            .await
            .unwrap();
        while let Ok(update) = setup.receiver.try_recv() {
            if let Update::Report { text, warning } = update {
                reports.push((text, warning));
            }
        }
        assert!(
            reports
                .iter()
                .any(|(text, warning)| !warning && text.contains("cached 30%")),
            "the user's usage report keeps the cached share: {reports:?}"
        );
    }

    #[tokio::test]
    async fn model_drop_after_following_the_default_keeps_the_parent_round() {
        let mut first = FakePlan::new(
            "instance-1",
            attached(5, "line-1", 5),
            reconnect_directory("line-1"),
        );
        first.pages = vec![
            FakePage {
                branch: "line-1".into(),
                through: 5,
                catch_up: false,
                value: line_one_page(),
            },
            FakePage {
                branch: "main".into(),
                through: 2,
                catch_up: false,
                value: parent_page(),
            },
        ];
        first.models = vec![FakeReply::Value(model_reply("line-1", 5, "model-a"))];

        let mut dropped = FakePlan::new(
            "instance-2",
            attached(10, "line-2", 10),
            reconnect_directory("line-2"),
        );
        dropped.pages = vec![
            caught_up("line-1", 5),
            caught_up("main", 6),
            caught_up("line-2", 10),
            FakePage {
                branch: "line-2".into(),
                through: 10,
                catch_up: false,
                value: line_two_page(),
            },
            FakePage {
                branch: "main".into(),
                through: 6,
                catch_up: false,
                value: line_two_parent_page(),
            },
        ];
        dropped.notices = vec![live_text(11, "X")];
        dropped.drop_at = Some(("session.model.get", 1));

        let mut recovered = FakePlan::new(
            "instance-2",
            attached(10, "line-2", 10),
            reconnect_directory("line-2"),
        );
        recovered.pages = vec![
            caught_up("line-1", 5),
            caught_up("main", 6),
            FakePage {
                branch: "line-2".into(),
                through: 11,
                catch_up: true,
                value: page(11, vec![text(11, "r-live", "X")]),
            },
            FakePage {
                branch: "main".into(),
                through: 6,
                catch_up: false,
                value: line_two_parent_page(),
            },
        ];
        recovered.models = vec![FakeReply::Value(model_reply("line-2", 10, "model-b"))];
        recovered.permissions = vec![permission_reply("read-only")];

        let mut setup = fake_setup(vec![first, dropped, recovered]).await;
        setup.attach().await;
        setup.disconnect().await;
        let updates = setup.drive().await;
        assert_eq!(
            setup.daemon.connections(),
            3,
            "the parent send error recovers on a fresh connection: requests={:?}",
            setup.daemon.requests.lock().unwrap()
        );
        let requests = setup.daemon.requests.lock().unwrap().clone();
        for connection in [1, 2] {
            assert_eq!(
                requests
                    .iter()
                    .filter(|request| request["connection"] == connection)
                    .filter(|request| request["method"] == "session.attach")
                    .count(),
                1,
                "connection {connection} attaches once: {requests:?}"
            );
        }
        let snapshot = setup.last_snapshot(&updates);
        assert_eq!(snapshot.focus, "line-2");
        let texts: Vec<String> = snapshot.rows.iter().map(|row| row.text.clone()).collect();
        assert_ordered(&texts, &["shared parent", "B parent", "B only", "X"]);
        let last_model = updates.iter().rev().find_map(|update| match update {
            Update::Ready(configuration) => Some(configuration.model_id.as_str()),
            _ => None,
        });
        assert_eq!(last_model, Some("model-b"));
        assert!(
            setup.worker.task_history["line-2"].done,
            "the child inventory completed"
        );
        assert_eq!(
            texts.iter().filter(|text| text.as_str() == "X").count(),
            1,
            "live output after the window watermark appears once: {texts:?}"
        );
        setup
            .worker
            .command(Command::Submit {
                text: "next".into(),
                mode: crate::model::session::SubmitMode::Queue,
                line: "line-2".into(),
                session: Origin::Session("s1".into()),
            })
            .await
            .unwrap();
        let _ = setup.drive().await;
        assert_eq!(
            setup.submits().last().unwrap()["params"]["branchId"],
            json!("line-2")
        );
    }

    #[tokio::test]
    async fn lagged_permission_error_then_drop_retries_once_on_the_new_default() {
        let mut first = FakePlan::new(
            "instance-1",
            attached(5, "line-1", 5),
            reconnect_directory("line-1"),
        );
        first.attaches = vec![attached(5, "line-1", 5), attached(10, "line-2", 10)];
        first.directories = vec![reconnect_directory("line-1"), reconnect_directory("line-2")];
        first.pages = vec![
            FakePage {
                branch: "line-1".into(),
                through: 5,
                catch_up: false,
                value: line_one_page(),
            },
            FakePage {
                branch: "main".into(),
                through: 2,
                catch_up: false,
                value: parent_page(),
            },
            FakePage {
                branch: "line-2".into(),
                through: 10,
                catch_up: false,
                value: line_two_page(),
            },
            FakePage {
                branch: "main".into(),
                through: 6,
                catch_up: false,
                value: line_two_parent_page(),
            },
        ];
        first.permissions = vec![
            permission_reply("workspace-write"),
            json!({"error":"Server is shutting down"}),
        ];
        first.drop_after_permission_error = true;

        let mut second = FakePlan::new(
            "instance-2",
            attached(10, "line-2", 10),
            reconnect_directory("line-2"),
        );
        second.pages = vec![
            FakePage {
                branch: "line-2".into(),
                through: 10,
                catch_up: false,
                value: line_two_page(),
            },
            FakePage {
                branch: "main".into(),
                through: 6,
                catch_up: false,
                value: line_two_parent_page(),
            },
        ];
        second.models = vec![FakeReply::Value(model_reply("line-2", 10, "model-b"))];
        second.permissions = vec![permission_reply("read-only")];

        let mut setup = fake_setup(vec![first, second]).await;
        setup.attach().await;
        setup.worker.message(lagged()).await.unwrap();
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        assert_eq!(snapshot.focus, "line-2");
        let permissions: Vec<_> = updates
            .iter()
            .filter_map(|update| match update {
                Update::Permissions(result) => Some(result),
                _ => None,
            })
            .collect();
        assert!(
            permissions.iter().any(|result| result.is_err()),
            "the error reaches the UI: {permissions:?}"
        );
        let last = permissions
            .last()
            .and_then(|result| result.as_ref().ok())
            .map(|policy| policy.preset);
        assert_eq!(
            last,
            Some(dim_agent_types::PermissionPreset::ReadOnly),
            "the last permission update is the new default's policy: {permissions:?}"
        );
        let reads: Vec<_> = setup
            .daemon
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request["connection"] == 1)
            .filter(|request| request["method"] == "session.permission.get")
            .cloned()
            .collect();
        assert_eq!(reads.len(), 1, "one permission read on the last connection");
        assert_eq!(reads[0]["params"]["branchId"], json!("line-2"));
    }

    #[tokio::test]
    async fn a_main_history_drop_keeps_the_unchanged_request_sequence() {
        let mut first = FakePlan::new(
            "instance-1",
            attached(6, "main", 6),
            directory("main", vec![branch("main", None, None, 6)]),
        );
        first.drop_at = Some(("session.history", 1));

        let mut second = FakePlan::new(
            "instance-1",
            attached(6, "main", 6),
            directory("main", vec![branch("main", None, None, 6)]),
        );
        second.pages = vec![FakePage {
            branch: "main".into(),
            through: 6,
            catch_up: false,
            value: root_window(),
        }];

        let mut setup = fake_setup(vec![first, second]).await;
        setup
            .worker
            .attach("s1".into(), SwitchKind::Resumed, false)
            .await
            .unwrap();
        let updates = setup.drive().await;
        assert_eq!(setup.daemon.connections(), 2);
        let snapshot = setup.last_snapshot(&updates);
        assert_eq!(snapshot.focus, "main");
        let methods: Vec<String> = setup
            .daemon
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request["connection"] == 1)
            .filter_map(|request| request["method"].as_str().map(str::to_owned))
            .collect();
        assert_eq!(
            methods,
            vec![
                "session.attach",
                "session.methods",
                "session.branches",
                "session.history",
                "session.input.pending",
                "session.turn.get",
            ],
            "the unchanged main reconnect keeps the exact request sequence"
        );
    }

    #[tokio::test]
    async fn a_main_permission_error_then_lagged_does_not_add_a_permission_read() {
        let mut plan = FakePlan::new(
            "instance-1",
            attached(6, "main", 6),
            directory("main", vec![branch("main", None, None, 6)]),
        );
        plan.pages = vec![
            FakePage {
                branch: "main".into(),
                through: 6,
                catch_up: false,
                value: root_window(),
            },
            FakePage {
                branch: "main".into(),
                through: 6,
                catch_up: false,
                value: root_window(),
            },
        ];
        plan.permissions = vec![json!({"error":"Server is shutting down"})];

        let mut setup = fake_setup(vec![plan]).await;
        setup.attach().await;
        setup.worker.message(lagged()).await.unwrap();
        let _ = setup.drive().await;
        let reads = setup
            .daemon
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request["method"] == "session.permission.get")
            .count();
        assert_eq!(reads, 1, "the failed main read is not retried after lagged");
    }

    #[tokio::test]
    async fn unchanged_main_reconnect_keeps_the_request_sequence() {
        let mut first = FakePlan::new(
            "instance-1",
            attached(6, "main", 6),
            directory("main", vec![branch("main", None, None, 6)]),
        );
        first.pages = vec![FakePage {
            branch: "main".into(),
            through: 6,
            catch_up: false,
            value: root_window(),
        }];
        let mut second = FakePlan::new(
            "instance-1",
            attached(6, "main", 6),
            directory("main", vec![branch("main", None, None, 6)]),
        );
        second.pages = vec![caught_up("main", 6)];
        second.permissions = vec![permission_reply("read-only")];

        let mut setup = fake_setup(vec![first, second]).await;
        setup.attach().await;
        setup.disconnect().await;
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        assert_eq!(snapshot.focus, "main");
        let texts: Vec<String> = snapshot.rows.iter().map(|row| row.text.clone()).collect();
        assert_ordered(&texts, &["root question", "root answer"]);
        let methods: Vec<String> = setup
            .daemon
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request["connection"] == 1)
            .filter_map(|request| request["method"].as_str().map(str::to_owned))
            .collect();
        assert_eq!(
            methods,
            vec![
                "session.attach",
                "session.methods",
                "session.branches",
                "session.history",
                "session.input.pending",
                "session.turn.get",
                "session.permission.get",
            ],
            "the unchanged main reconnect keeps the exact request sequence"
        );
        setup.worker.submit("next".into(), "queue").await;
        assert_eq!(
            setup.submits().last().unwrap()["params"]["branchId"],
            json!("main")
        );
    }

    #[tokio::test]
    async fn setting_a_viewed_child_as_default_keeps_its_rows_and_reads_parent_on_earlier() {
        let b_window = || {
            display_page(
                6,
                Some(3),
                vec![
                    consumed(3, "parent-q"),
                    message(4, "b-q", "B question"),
                    applied(5, "b-q"),
                    text(6, "b-a", "B answer"),
                ],
            )
        };
        let mut first = with_display(FakePlan::new(
            "instance-1",
            attached(6, "main", 6),
            directory(
                "main",
                vec![
                    branch("main", None, None, 6),
                    branch("line-2", Some("main"), Some(2), 6),
                ],
            ),
        ));
        first.pages = vec![
            FakePage {
                branch: "main".into(),
                through: 6,
                catch_up: false,
                value: display_page(
                    6,
                    Some(1),
                    vec![
                        message(1, "parent-q", "shared parent"),
                        applied(2, "parent-q"),
                        text(3, "main-a", "main answer"),
                    ],
                ),
            },
            FakePage {
                branch: "line-2".into(),
                through: 6,
                catch_up: false,
                value: b_window(),
            },
        ];
        first.drop_at = Some(("session.model.get", 1));

        let mut recovered = with_display(FakePlan::new(
            "instance-2",
            attached(6, "line-2", 6),
            directory(
                "line-2",
                vec![
                    branch("main", None, None, 6),
                    branch("line-2", Some("main"), Some(2), 6),
                ],
            ),
        ));
        recovered.pages = vec![
            display_caught_up("main", 6),
            display_caught_up("line-2", 6),
            FakePage {
                branch: "line-2".into(),
                through: 6,
                catch_up: false,
                value: display_page(6, Some(1), Vec::new()),
            },
            FakePage {
                branch: "main".into(),
                through: 2,
                catch_up: false,
                value: display_page(
                    2,
                    Some(1),
                    vec![
                        message(1, "parent-q", "shared parent"),
                        applied(2, "parent-q"),
                    ],
                ),
            },
        ];
        recovered.models = vec![FakeReply::Value(model_reply("line-2", 6, "model-b"))];
        recovered.permissions = vec![permission_reply("read-only")];

        let mut setup = fake_setup(vec![first, recovered]).await;
        setup.attach().await;
        setup
            .worker
            .command(Command::FocusLine("line-2".into()))
            .await
            .unwrap();
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        assert_eq!(snapshot.focus, "line-2");
        let texts: Vec<String> = snapshot.rows.iter().map(|row| row.text.clone()).collect();
        assert_ordered(&texts, &["B question", "B answer"]);

        setup
            .worker
            .command(Command::SetDefaultLine {
                session_id: "s1".into(),
                projection_id: snapshot.projection_id,
                branch_id: "line-2".into(),
            })
            .await
            .unwrap();
        let _ = setup.drive().await;
        setup.recover_closed().await;
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        assert_eq!(snapshot.focus, "line-2");
        assert_eq!(snapshot.default_branch_id, "line-2");
        let texts: Vec<String> = snapshot.rows.iter().map(|row| row.text.clone()).collect();
        assert_ordered(&texts, &["B question", "B answer"]);

        setup
            .worker
            .command(Command::Earlier {
                line: "line-2".into(),
                session: Origin::Session("s1".into()),
                report_start: false,
            })
            .await
            .unwrap();
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        let texts: Vec<String> = snapshot.rows.iter().map(|row| row.text.clone()).collect();
        assert_eq!(
            texts,
            vec!["shared parent", "B question", "B answer"],
            "requests={:?}",
            setup.daemon.requests.lock().unwrap()
        );
        assert!(
            setup.worker.task_history["line-2"]
                .consumed
                .contains("parent-q"),
            "the consumed parent input is released"
        );
        setup
            .worker
            .command(Command::Submit {
                text: "next".into(),
                mode: crate::model::session::SubmitMode::Queue,
                line: "line-2".into(),
                session: Origin::Session("s1".into()),
            })
            .await
            .unwrap();
        let _ = setup.drive().await;
        assert_eq!(
            setup.submits().last().unwrap()["params"]["branchId"],
            json!("line-2")
        );
    }

    #[tokio::test]
    async fn reconnect_to_a_viewed_default_reads_parent_on_earlier_and_keeps_the_next_manual_focus()
    {
        let b_window = || {
            display_page(
                10,
                Some(7),
                vec![
                    consumed(7, "parent-q"),
                    message(8, "b-q", "B question"),
                    applied(9, "b-q"),
                    text(10, "b-a", "B answer"),
                ],
            )
        };
        let mut first = with_display(FakePlan::new(
            "instance-1",
            attached(5, "line-1", 5),
            manual_directory("line-1"),
        ));
        first.pages = vec![
            FakePage {
                branch: "line-1".into(),
                through: 5,
                catch_up: false,
                value: display_page(
                    5,
                    Some(1),
                    vec![
                        consumed(3, "parent-q"),
                        message(4, "a-only", "A only"),
                        applied(5, "a-only"),
                    ],
                ),
            },
            FakePage {
                branch: "main".into(),
                through: 2,
                catch_up: false,
                value: display_page(
                    2,
                    Some(1),
                    vec![
                        message(1, "parent-q", "shared parent"),
                        applied(2, "parent-q"),
                    ],
                ),
            },
            FakePage {
                branch: "line-2".into(),
                through: 10,
                catch_up: false,
                value: b_window(),
            },
        ];
        first.models = vec![FakeReply::Value(model_reply("line-1", 5, "model-a"))];

        let mut followed = with_display(FakePlan::new(
            "instance-2",
            attached(10, "line-2", 10),
            manual_directory("line-2"),
        ));
        followed.pages = vec![
            display_caught_up("main", 6),
            display_caught_up("line-1", 5),
            display_caught_up("line-2", 10),
            display_caught_up("line-3", 4),
            FakePage {
                branch: "line-2".into(),
                through: 10,
                catch_up: false,
                value: display_page(10, Some(1), Vec::new()),
            },
            FakePage {
                branch: "main".into(),
                through: 6,
                catch_up: false,
                value: display_page(
                    6,
                    Some(1),
                    vec![
                        message(1, "parent-q", "shared parent"),
                        applied(2, "parent-q"),
                    ],
                ),
            },
        ];
        followed.models = vec![FakeReply::Value(model_reply("line-2", 10, "model-b"))];
        followed.permissions = vec![permission_reply("read-only")];

        let mut third = with_display(FakePlan::new(
            "instance-2",
            attached(4, "line-3", 4),
            manual_directory("line-3"),
        ));
        third.pages = vec![
            display_caught_up("main", 6),
            display_caught_up("line-1", 5),
            display_caught_up("line-2", 10),
            display_caught_up("line-3", 4),
            FakePage {
                branch: "line-3".into(),
                through: 4,
                catch_up: false,
                value: display_page(
                    4,
                    Some(1),
                    vec![message(3, "c-q", "C question"), applied(4, "c-q")],
                ),
            },
            FakePage {
                branch: "main".into(),
                through: 2,
                catch_up: false,
                value: display_page(
                    2,
                    Some(1),
                    vec![
                        message(1, "parent-q", "shared parent"),
                        applied(2, "parent-q"),
                    ],
                ),
            },
        ];
        third.models = vec![FakeReply::Value(model_reply("line-3", 4, "model-c"))];
        third.permissions = vec![permission_reply("read-only")];

        let mut setup = fake_setup(vec![first, followed, third]).await;
        setup.attach().await;
        setup
            .worker
            .command(Command::FocusLine("line-2".into()))
            .await
            .unwrap();
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        assert_eq!(snapshot.focus, "line-2");
        let texts: Vec<String> = snapshot.rows.iter().map(|row| row.text.clone()).collect();
        assert_ordered(&texts, &["B question", "B answer"]);

        setup.disconnect().await;
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        assert_eq!(snapshot.focus, "line-2");
        assert_eq!(snapshot.default_branch_id, "line-2");
        assert!(!setup.worker.following_default);
        let texts: Vec<String> = snapshot.rows.iter().map(|row| row.text.clone()).collect();
        assert_ordered(&texts, &["B question", "B answer"]);
        let reads: Vec<_> = setup
            .daemon
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request["connection"] == 1)
            .filter(|request| request["method"] == "session.history.display")
            .filter(|request| request["params"]["branchId"] == "line-2")
            .cloned()
            .collect();
        assert!(
            reads.iter().any(|request| request["params"]["after"] == 10),
            "the reconnect catches up instead of rebuilding: {reads:?}"
        );
        assert!(
            !reads
                .iter()
                .any(|request| request["params"]["through"] == 10),
            "the reconnect does not reread the whole child window: {reads:?}"
        );

        setup
            .worker
            .command(Command::Earlier {
                line: "line-2".into(),
                session: Origin::Session("s1".into()),
                report_start: false,
            })
            .await
            .unwrap();
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        let texts: Vec<String> = snapshot.rows.iter().map(|row| row.text.clone()).collect();
        assert_ordered(&texts, &["shared parent", "B question", "B answer"]);
        setup
            .worker
            .command(Command::Submit {
                text: "next".into(),
                mode: crate::model::session::SubmitMode::Queue,
                line: "line-2".into(),
                session: Origin::Session("s1".into()),
            })
            .await
            .unwrap();
        let _ = setup.drive().await;

        setup.disconnect().await;
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        assert_eq!(snapshot.focus, "line-2");
        assert_eq!(snapshot.default_branch_id, "line-3");
        assert!(!setup.worker.following_default);
        setup
            .worker
            .command(Command::Submit {
                text: "again".into(),
                mode: crate::model::session::SubmitMode::Queue,
                line: "line-2".into(),
                session: Origin::Session("s1".into()),
            })
            .await
            .unwrap();
        let _ = setup.drive().await;
        let submits: Vec<_> = setup
            .daemon
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request["method"] == "session.submit")
            .map(|request| {
                (
                    request["connection"].as_u64(),
                    request["params"]["text"].as_str().map(str::to_owned),
                    request["params"]["branchId"].as_str().map(str::to_owned),
                )
            })
            .collect();
        assert_eq!(
            submits,
            vec![
                (Some(1), Some("next".into()), Some("line-2".into())),
                (Some(2), Some("again".into()), Some("line-2".into())),
            ],
            "both submits go to the viewed child after the reconnect"
        );
    }

    #[tokio::test]
    async fn a_manual_focus_survives_the_default_change_and_reads_parent_after_selecting_it_back() {
        let b_window = || {
            display_page(
                10,
                Some(7),
                vec![
                    consumed(7, "parent-q"),
                    message(8, "b-q", "B question"),
                    applied(9, "b-q"),
                    text(10, "b-a", "B answer"),
                ],
            )
        };
        let mut first = with_display(FakePlan::new(
            "instance-1",
            attached(5, "line-1", 5),
            manual_directory("line-1"),
        ));
        first.pages = vec![
            FakePage {
                branch: "line-1".into(),
                through: 5,
                catch_up: false,
                value: display_page(
                    5,
                    Some(1),
                    vec![
                        consumed(3, "parent-q"),
                        message(4, "a-only", "A only"),
                        applied(5, "a-only"),
                    ],
                ),
            },
            FakePage {
                branch: "main".into(),
                through: 2,
                catch_up: false,
                value: display_page(
                    2,
                    Some(1),
                    vec![
                        message(1, "parent-q", "shared parent"),
                        applied(2, "parent-q"),
                    ],
                ),
            },
            FakePage {
                branch: "line-2".into(),
                through: 10,
                catch_up: false,
                value: b_window(),
            },
            FakePage {
                branch: "line-3".into(),
                through: 4,
                catch_up: false,
                value: display_page(
                    4,
                    Some(3),
                    vec![message(3, "c-q", "C question"), applied(4, "c-q")],
                ),
            },
        ];
        first.models = vec![FakeReply::Value(model_reply("line-1", 5, "model-a"))];

        let mut followed = with_display(FakePlan::new(
            "instance-2",
            attached(10, "line-2", 10),
            manual_directory("line-2"),
        ));
        followed.pages = vec![
            display_caught_up("main", 6),
            display_caught_up("line-1", 5),
            display_caught_up("line-2", 10),
            display_caught_up("line-3", 4),
            FakePage {
                branch: "line-2".into(),
                through: 10,
                catch_up: false,
                value: display_page(10, Some(1), Vec::new()),
            },
            FakePage {
                branch: "main".into(),
                through: 6,
                catch_up: false,
                value: display_page(
                    6,
                    Some(1),
                    vec![
                        message(1, "parent-q", "shared parent"),
                        applied(2, "parent-q"),
                    ],
                ),
            },
        ];
        followed.models = vec![FakeReply::Value(model_reply("line-2", 10, "model-b"))];
        followed.permissions = vec![permission_reply("read-only")];

        let mut setup = fake_setup(vec![first, followed]).await;
        setup.attach().await;
        setup
            .worker
            .command(Command::FocusLine("line-2".into()))
            .await
            .unwrap();
        setup.drive().await;
        setup
            .worker
            .command(Command::FocusLine("line-3".into()))
            .await
            .unwrap();
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        assert_eq!(snapshot.focus, "line-3");

        setup.disconnect().await;
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        assert_eq!(snapshot.focus, "line-3");
        assert_eq!(snapshot.default_branch_id, "line-2");
        assert!(!setup.worker.following_default);
        setup
            .worker
            .command(Command::Submit {
                text: "on-c".into(),
                mode: crate::model::session::SubmitMode::Queue,
                line: "line-3".into(),
                session: Origin::Session("s1".into()),
            })
            .await
            .unwrap();
        let _ = setup.drive().await;
        assert_eq!(
            setup.submits().last().unwrap()["params"]["branchId"],
            json!("line-3")
        );

        setup
            .worker
            .command(Command::FocusLine("line-2".into()))
            .await
            .unwrap();
        setup.drive().await;
        setup
            .worker
            .command(Command::Earlier {
                line: "line-2".into(),
                session: Origin::Session("s1".into()),
                report_start: false,
            })
            .await
            .unwrap();
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        let texts: Vec<String> = snapshot.rows.iter().map(|row| row.text.clone()).collect();
        assert_ordered(&texts, &["shared parent", "B question", "B answer"]);
        setup
            .worker
            .command(Command::Submit {
                text: "on-b".into(),
                mode: crate::model::session::SubmitMode::Queue,
                line: "line-2".into(),
                session: Origin::Session("s1".into()),
            })
            .await
            .unwrap();
        let _ = setup.drive().await;
        assert_eq!(
            setup.submits().last().unwrap()["params"]["branchId"],
            json!("line-2")
        );
    }

    #[tokio::test]
    async fn a_side_line_that_becomes_the_default_shows_its_body_and_parent() {
        let mut first = with_display(FakePlan::new(
            "instance-1",
            attached(6, "main", 6),
            directory("main", vec![branch("main", None, None, 6)]),
        ));
        first.pages = vec![
            FakePage {
                branch: "main".into(),
                through: 6,
                catch_up: false,
                value: display_page(
                    6,
                    Some(1),
                    vec![
                        message(1, "parent-q", "shared parent"),
                        applied(2, "parent-q"),
                        text(3, "main-a", "main answer"),
                    ],
                ),
            },
            FakePage {
                branch: "line-2".into(),
                through: 10,
                catch_up: false,
                value: display_page(
                    10,
                    Some(7),
                    vec![
                        consumed(7, "parent-q"),
                        message(8, "b-q", "B question"),
                        applied(9, "b-q"),
                        text(10, "b-a", "B answer"),
                    ],
                ),
            },
        ];
        first.permissions = vec![permission_reply("workspace-write")];

        let mut followed = with_display(FakePlan::new(
            "instance-2",
            attached(10, "line-2", 10),
            directory(
                "line-2",
                vec![
                    branch("main", None, None, 6),
                    branch("line-2", Some("main"), Some(6), 10),
                ],
            ),
        ));
        followed.pages = vec![
            display_caught_up("main", 6),
            display_caught_up("line-2", 10),
            FakePage {
                branch: "line-2".into(),
                through: 10,
                catch_up: false,
                value: display_page(
                    10,
                    Some(7),
                    vec![
                        consumed(7, "parent-q"),
                        message(8, "b-q", "B question"),
                        applied(9, "b-q"),
                        text(10, "b-a", "B answer"),
                    ],
                ),
            },
            FakePage {
                branch: "main".into(),
                through: 6,
                catch_up: false,
                value: display_page(
                    6,
                    Some(1),
                    vec![
                        message(1, "parent-q", "shared parent"),
                        applied(2, "parent-q"),
                    ],
                ),
            },
        ];
        followed.permissions = vec![permission_reply("read-only")];

        let mut setup = fake_setup(vec![first, followed]).await;
        setup.attach().await;
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        setup
            .worker
            .command(Command::OpenLine {
                session_id: "s1".into(),
                projection_id: snapshot.projection_id,
                parent: "main".into(),
                at: 6,
                prompt: "side task".into(),
                title: None,
            })
            .await
            .unwrap();
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        assert_eq!(
            snapshot.side.as_ref().map(|side| side.id.as_str()),
            Some("line-2")
        );

        setup.disconnect().await;
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        assert_eq!(snapshot.focus, "line-2");
        assert_eq!(snapshot.default_branch_id, "line-2");
        assert!(
            snapshot.side.is_none(),
            "the side line collapses into the default"
        );
        let texts: Vec<String> = snapshot.rows.iter().map(|row| row.text.clone()).collect();
        assert_eq!(
            texts,
            vec!["shared parent", "B question", "B answer"],
            "rows={:#?} requests={:?}",
            snapshot.rows,
            setup.daemon.requests.lock().unwrap()
        );
        assert_eq!(snapshot.task_history_loading, 0);
        assert_eq!(
            setup
                .daemon
                .requests
                .lock()
                .unwrap()
                .iter()
                .filter(|request| request["connection"] == 1)
                .filter(|request| request["method"] == "session.attach")
                .count(),
            1,
            "the reconnect attaches once"
        );
    }

    #[tokio::test]
    async fn switching_a_child_default_back_to_main_reads_main_permission_once() {
        let mut first = FakePlan::new(
            "instance-1",
            attached(5, "line-1", 5),
            reconnect_directory("line-1"),
        );
        first.attaches = vec![attached(5, "line-1", 5), attached(6, "main", 6)];
        first.directories = vec![
            reconnect_directory("line-1"),
            directory("main", vec![branch("main", None, None, 6)]),
        ];
        first.pages = vec![
            FakePage {
                branch: "line-1".into(),
                through: 5,
                catch_up: false,
                value: line_one_page(),
            },
            FakePage {
                branch: "main".into(),
                through: 6,
                catch_up: false,
                value: root_window(),
            },
        ];
        first.permissions = vec![
            permission_reply("workspace-write"),
            json!({"error":"Server is shutting down"}),
        ];
        first.drop_after_permission_error = true;

        let mut second = FakePlan::new(
            "instance-2",
            attached(6, "main", 6),
            directory("main", vec![branch("main", None, None, 6)]),
        );
        second.pages = vec![FakePage {
            branch: "main".into(),
            through: 6,
            catch_up: false,
            value: root_window(),
        }];
        second.permissions = vec![permission_reply("read-only")];

        let mut setup = fake_setup(vec![first, second]).await;
        setup.attach().await;
        setup.worker.message(lagged()).await.unwrap();
        let updates = setup.drive().await;
        let permissions: Vec<_> = updates
            .iter()
            .filter_map(|update| match update {
                Update::Permissions(result) => Some(result),
                _ => None,
            })
            .collect();
        assert!(
            permissions.iter().any(|result| result.is_err()),
            "the main permission error reaches the UI: {permissions:?}"
        );
        let last = permissions
            .last()
            .and_then(|result| result.as_ref().ok())
            .map(|policy| policy.preset);
        assert_eq!(
            last,
            Some(dim_agent_types::PermissionPreset::ReadOnly),
            "the recovered main policy wins: {permissions:?}"
        );
        let reads: Vec<_> = setup
            .daemon
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request["connection"] == 1)
            .filter(|request| request["method"] == "session.permission.get")
            .cloned()
            .collect();
        assert_eq!(
            reads.len(),
            1,
            "one main permission read on the last connection"
        );
        assert_eq!(reads[0]["params"]["branchId"], json!("main"));
    }

    #[tokio::test]
    async fn a_watched_task_output_is_read_again_after_the_default_changes() {
        let mut first = with_display(FakePlan::new(
            "instance-1",
            attached(6, "main", 6),
            directory("main", vec![branch("main", None, None, 6)]),
        ));
        first.pages = vec![FakePage {
            branch: "main".into(),
            through: 6,
            catch_up: false,
            value: display_page(6, Some(1), vec![message(1, "root-q", "root")]),
        }];
        first.permissions = vec![permission_reply("read-only")];
        first.outputs = vec!["before reconnect"];

        let mut second = with_display(FakePlan::new(
            "instance-2",
            attached(4, "line-3", 4),
            directory(
                "line-3",
                vec![
                    branch("main", None, None, 6),
                    branch("line-3", Some("main"), Some(2), 4),
                ],
            ),
        ));
        second.pages = vec![
            display_caught_up("main", 6),
            FakePage {
                branch: "line-3".into(),
                through: 4,
                catch_up: false,
                value: display_page(
                    4,
                    Some(1),
                    vec![message(3, "c-q", "C question"), text(4, "c-a", "C answer")],
                ),
            },
            FakePage {
                branch: "main".into(),
                through: 2,
                catch_up: false,
                value: display_page(
                    2,
                    Some(1),
                    vec![message(1, "root-q", "shared parent"), applied(2, "root-q")],
                ),
            },
        ];
        second.permissions = vec![permission_reply("read-only")];
        second.outputs = vec!["after reconnect"];

        let mut setup = fake_setup(vec![first, second]).await;
        setup
            .worker
            .attach("s1".into(), SwitchKind::Resumed, false)
            .await
            .unwrap();
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        setup
            .worker
            .command(Command::WatchTaskOutput {
                projection_id: snapshot.projection_id,
                target: Some(TaskTarget {
                    branch_id: "main".into(),
                    task_id: "task-1".into(),
                }),
            })
            .await
            .unwrap();
        let before = setup.output_text().await;
        assert_eq!(before, "before reconnect");

        setup.disconnect().await;
        let _ = setup.drive().await;
        let after = setup.output_text().await;
        assert_eq!(after, "after reconnect", "the target is watched again");
        let reads: Vec<_> = setup
            .daemon
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request["connection"] == 1)
            .filter(|request| request["method"] == "session.exec.output")
            .cloned()
            .collect();
        assert_eq!(reads.len(), 1, "one output read on the new connection");
        assert_eq!(reads[0]["params"]["branchId"], json!("main"));
        assert_eq!(reads[0]["params"]["taskId"], json!("task-1"));
        assert_eq!(
            setup
                .daemon
                .requests
                .lock()
                .unwrap()
                .iter()
                .filter(|request| request["connection"] == 1)
                .filter(|request| request["method"] == "session.attach")
                .count(),
            1,
            "the reconnect attaches once"
        );
    }

    #[tokio::test]
    async fn following_a_line_beside_a_side_line_keeps_both_bodies_when_the_default_changes() {
        let b_page = || {
            display_page(
                10,
                Some(7),
                vec![
                    consumed(7, "root-q"),
                    message(8, "b-q", "B question"),
                    applied(9, "b-q"),
                    text(10, "b-a", "B answer"),
                ],
            )
        };
        let mut first = with_display(FakePlan::new(
            "instance-1",
            attached(5, "line-1", 5),
            directory(
                "line-1",
                vec![
                    branch("main", None, None, 6),
                    branch("line-1", Some("main"), Some(2), 5),
                    branch("line-2", Some("main"), Some(6), 10),
                ],
            ),
        ));
        first.pages = vec![
            FakePage {
                branch: "line-1".into(),
                through: 5,
                catch_up: false,
                value: display_page(
                    5,
                    Some(1),
                    vec![
                        consumed(3, "parent-q"),
                        message(4, "a-only", "A only"),
                        applied(5, "a-only"),
                    ],
                ),
            },
            FakePage {
                branch: "main".into(),
                through: 2,
                catch_up: false,
                value: display_page(
                    2,
                    Some(1),
                    vec![
                        message(1, "parent-q", "shared parent"),
                        applied(2, "parent-q"),
                    ],
                ),
            },
            FakePage {
                branch: "line-2".into(),
                through: 10,
                catch_up: false,
                value: b_page(),
            },
        ];
        first.models = vec![FakeReply::Value(model_reply("line-1", 5, "model-a"))];
        first.permissions = vec![permission_reply("workspace-write")];

        let mut second = with_display(FakePlan::new(
            "instance-2",
            attached(6, "line-3", 6),
            directory(
                "line-3",
                vec![
                    branch("main", None, None, 6),
                    branch("line-1", Some("main"), Some(2), 5),
                    branch("line-2", Some("main"), Some(6), 10),
                    branch("line-3", Some("main"), Some(2), 6),
                ],
            ),
        ));
        second.pages = vec![
            display_caught_up("main", 6),
            display_caught_up("line-1", 5),
            display_caught_up("line-2", 10),
            FakePage {
                branch: "line-3".into(),
                through: 6,
                catch_up: false,
                value: display_page(
                    6,
                    Some(1),
                    vec![
                        consumed(3, "parent-q"),
                        message(4, "c-q", "C question"),
                        applied(5, "c-q"),
                        text(6, "c-a", "C answer"),
                    ],
                ),
            },
            FakePage {
                branch: "main".into(),
                through: 2,
                catch_up: false,
                value: display_page(
                    2,
                    Some(1),
                    vec![
                        message(1, "parent-q", "shared parent"),
                        applied(2, "parent-q"),
                    ],
                ),
            },
        ];
        second.permissions = vec![permission_reply("read-only")];

        let mut setup = fake_setup(vec![first, second]).await;
        setup
            .worker
            .attach("s1".into(), SwitchKind::Resumed, false)
            .await
            .unwrap();
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        setup
            .worker
            .command(Command::OpenLine {
                session_id: "s1".into(),
                projection_id: snapshot.projection_id,
                parent: "main".into(),
                at: 6,
                prompt: "side task".into(),
                title: None,
            })
            .await
            .unwrap();
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        assert_eq!(snapshot.focus, "line-1");
        assert_eq!(
            snapshot.side.as_ref().map(|side| side.id.as_str()),
            Some("line-2")
        );
        let side_texts: Vec<String> = snapshot
            .side
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .map(|row| row.text.clone())
            .collect();
        assert_ordered(&side_texts, &["B question", "B answer"]);

        setup.disconnect().await;
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        assert_eq!(snapshot.focus, "line-3");
        assert_eq!(snapshot.default_branch_id, "line-3");
        assert_eq!(
            snapshot.side.as_ref().map(|side| side.id.as_str()),
            Some("line-2")
        );
        let texts: Vec<String> = snapshot.rows.iter().map(|row| row.text.clone()).collect();
        assert_ordered(&texts, &["shared parent", "C question", "C answer"]);
        let side_texts: Vec<String> = snapshot
            .side
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .map(|row| row.text.clone())
            .collect();
        assert_ordered(&side_texts, &["B question", "B answer"]);
        assert_eq!(
            side_texts
                .iter()
                .filter(|text| text.as_str() == "B answer")
                .count(),
            1,
            "B's rows appear once: {side_texts:?}"
        );
        let requests = setup.daemon.requests.lock().unwrap().clone();
        let second_connection = |branch: &str| {
            requests
                .iter()
                .filter(|request| request["connection"] == 1)
                .filter(|request| request["method"] == "session.history.display")
                .filter(|request| request["params"]["branchId"] == branch)
                .cloned()
                .collect::<Vec<_>>()
        };
        let line_1 = second_connection("line-1");
        assert!(
            line_1.iter().any(|request| request["params"]["after"] == 5),
            "A is caught up from 5: {line_1:?}"
        );
        let line_2 = second_connection("line-2");
        assert!(
            line_2
                .iter()
                .any(|request| request["params"]["after"] == 10),
            "B is caught up from 10: {line_2:?}"
        );
        for (branch, reads) in [("line-1", &line_1), ("line-2", &line_2)] {
            assert!(
                reads
                    .iter()
                    .all(|request| request["params"]["after"].is_number()),
                "{branch} is caught up by position: {reads:?}"
            );
            assert!(
                reads
                    .iter()
                    .all(|request| request["params"]["through"].is_null()),
                "{branch} is not read as a whole window: {reads:?}"
            );
        }
        let main_reads = second_connection("main");
        assert!(
            main_reads
                .iter()
                .any(|request| request["params"]["after"] == 6),
            "main is caught up by position: {main_reads:?}"
        );
        assert!(
            !main_reads
                .iter()
                .any(|request| request["params"]["through"] == 6),
            "main is not read as a whole window: {main_reads:?}"
        );
        assert!(
            second_connection("line-3")
                .iter()
                .any(|request| request["params"]["through"] == 6),
            "the followed focus reads its first window"
        );
        assert_eq!(
            requests
                .iter()
                .filter(|request| request["connection"] == 1)
                .filter(|request| request["method"] == "session.attach")
                .count(),
            1,
            "the reconnect attaches once"
        );
        setup
            .worker
            .command(Command::Submit {
                text: "to-c".into(),
                mode: crate::model::session::SubmitMode::Queue,
                line: "line-3".into(),
                session: Origin::Session("s1".into()),
            })
            .await
            .unwrap();
        let _ = setup.drive().await;
        assert_eq!(
            setup.submits().last().unwrap()["params"]["branchId"],
            json!("line-3")
        );
    }

    #[tokio::test]
    async fn a_lagged_side_branch_is_read_again_with_the_new_default() {
        let b_page = || {
            display_page(
                10,
                Some(7),
                vec![
                    consumed(7, "root-q"),
                    message(8, "b-q", "B question"),
                    applied(9, "b-q"),
                    text(10, "b-a", "B answer"),
                ],
            )
        };
        let c_page = || {
            display_page(
                6,
                Some(1),
                vec![
                    consumed(3, "root-q"),
                    message(4, "c-q", "C question"),
                    applied(5, "c-q"),
                    text(6, "c-a", "C answer"),
                ],
            )
        };
        let parent = || {
            display_page(
                2,
                Some(1),
                vec![message(1, "root-q", "shared parent"), applied(2, "root-q")],
            )
        };
        let mut plan = with_display(FakePlan::new(
            "instance-1",
            attached(6, "main", 6),
            directory("main", vec![branch("main", None, None, 6)]),
        ));
        plan.attaches = vec![attached(6, "main", 6), attached(6, "line-3", 6)];
        plan.directories = vec![
            directory("main", vec![branch("main", None, None, 6)]),
            directory(
                "line-3",
                vec![
                    branch("main", None, None, 6),
                    branch("line-2", Some("main"), Some(6), 10),
                    branch("line-3", Some("main"), Some(2), 6),
                ],
            ),
        ];
        plan.pages = vec![
            FakePage {
                branch: "main".into(),
                through: 6,
                catch_up: false,
                value: display_page(
                    6,
                    Some(1),
                    vec![
                        message(1, "root-q", "shared parent"),
                        applied(2, "root-q"),
                        text(3, "main-a", "main answer"),
                    ],
                ),
            },
            FakePage {
                branch: "line-2".into(),
                through: 10,
                catch_up: false,
                value: b_page(),
            },
            FakePage {
                branch: "line-2".into(),
                through: 10,
                catch_up: false,
                value: b_page(),
            },
            FakePage {
                branch: "line-3".into(),
                through: 6,
                catch_up: false,
                value: c_page(),
            },
            FakePage {
                branch: "main".into(),
                through: 2,
                catch_up: false,
                value: parent(),
            },
        ];
        plan.permissions = vec![permission_reply("read-only"), permission_reply("read-only")];

        let mut setup = fake_setup(vec![plan]).await;
        setup
            .worker
            .attach("s1".into(), SwitchKind::Resumed, false)
            .await
            .unwrap();
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        setup
            .worker
            .command(Command::OpenLine {
                session_id: "s1".into(),
                projection_id: snapshot.projection_id,
                parent: "main".into(),
                at: 6,
                prompt: "side task".into(),
                title: None,
            })
            .await
            .unwrap();
        let _ = setup.drive().await;
        setup.worker.message(lagged()).await.unwrap();
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        assert_eq!(snapshot.focus, "line-3");
        assert_eq!(snapshot.default_branch_id, "line-3");
        assert_eq!(
            snapshot.side.as_ref().map(|side| side.id.as_str()),
            Some("line-2")
        );
        let texts: Vec<String> = snapshot.rows.iter().map(|row| row.text.clone()).collect();
        assert_ordered(&texts, &["shared parent", "C question", "C answer"]);
        let side_texts: Vec<String> = snapshot
            .side
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .map(|row| row.text.clone())
            .collect();
        assert_ordered(&side_texts, &["B question", "B answer"]);
        assert!(
            !side_texts.iter().any(|text| text == "shared parent"),
            "the side branch has no parent rows"
        );
        let b_read = setup.daemon.requests.lock().unwrap().iter().any(|request| {
            request["method"] == "session.history.display"
                && request["params"]["branchId"] == "line-2"
        });
        assert!(b_read, "the side branch is read after lagged");
        setup
            .worker
            .command(Command::Submit {
                text: "to-c".into(),
                mode: crate::model::session::SubmitMode::Queue,
                line: "line-3".into(),
                session: Origin::Session("s1".into()),
            })
            .await
            .unwrap();
        let _ = setup.drive().await;
        assert_eq!(
            setup.submits().last().unwrap()["params"]["branchId"],
            json!("line-3")
        );
    }

    #[tokio::test]
    async fn a_manual_focus_and_its_side_branch_survive_lagged_and_reconnect() {
        let b_page = || {
            display_page(
                10,
                Some(7),
                vec![
                    consumed(7, "root-q"),
                    message(8, "b-q", "B question"),
                    applied(9, "b-q"),
                    text(10, "b-a", "B answer"),
                ],
            )
        };
        let d_page = || {
            display_page(
                4,
                Some(1),
                vec![
                    consumed(1, "root-q"),
                    message(2, "d-q", "D question"),
                    applied(3, "d-q"),
                    text(4, "d-a", "D answer"),
                ],
            )
        };
        let c_page = || {
            display_page(
                9,
                Some(1),
                vec![
                    consumed(3, "root-q"),
                    message(8, "c-q", "C question"),
                    text(9, "c-a", "C answer"),
                ],
            )
        };
        let parent = || {
            display_page(
                2,
                Some(1),
                vec![message(1, "root-q", "shared parent"), applied(2, "root-q")],
            )
        };
        let mut first = with_display(FakePlan::new(
            "instance-1",
            attached(5, "line-1", 5),
            manual_directory("line-1"),
        ));
        first.created = vec!["line-4".into()];
        first.attaches = vec![attached(5, "line-1", 5), attached(9, "line-3", 9)];
        first.directories = vec![
            manual_directory("line-1"),
            directory(
                "line-3",
                vec![
                    branch("main", None, None, 6),
                    branch("line-2", Some("main"), Some(6), 10),
                    branch("line-3", Some("main"), Some(2), 9),
                    branch("line-4", Some("line-2"), Some(10), 4),
                ],
            ),
        ];
        first.pages = vec![
            FakePage {
                branch: "line-1".into(),
                through: 5,
                catch_up: false,
                value: display_page(5, Some(1), vec![message(4, "a-q", "A question")]),
            },
            FakePage {
                branch: "line-2".into(),
                through: 10,
                catch_up: false,
                value: b_page(),
            },
            FakePage {
                branch: "line-4".into(),
                through: 4,
                catch_up: false,
                value: d_page(),
            },
            FakePage {
                branch: "line-2".into(),
                through: 10,
                catch_up: false,
                value: b_page(),
            },
            FakePage {
                branch: "line-4".into(),
                through: 4,
                catch_up: false,
                value: d_page(),
            },
            FakePage {
                branch: "line-3".into(),
                through: 9,
                catch_up: false,
                value: c_page(),
            },
            FakePage {
                branch: "main".into(),
                through: 2,
                catch_up: false,
                value: parent(),
            },
        ];
        first.permissions = vec![permission_reply("read-only"), permission_reply("read-only")];

        let mut second = with_display(FakePlan::new(
            "instance-1",
            attached(5, "line-1", 5),
            directory(
                "line-1",
                vec![
                    branch("main", None, None, 6),
                    branch("line-1", Some("main"), Some(2), 5),
                    branch("line-2", Some("main"), Some(6), 10),
                    branch("line-3", Some("main"), Some(2), 9),
                    branch("line-4", Some("line-2"), Some(10), 4),
                ],
            ),
        ));
        second.pages = vec![
            display_caught_up("line-2", 10),
            display_caught_up("line-4", 4),
            display_caught_up("line-3", 9),
            display_caught_up("main", 6),
            FakePage {
                branch: "line-1".into(),
                through: 5,
                catch_up: false,
                value: display_page(5, Some(1), vec![message(4, "a-q", "A question")]),
            },
        ];
        second.permissions = vec![permission_reply("read-only")];

        let mut setup = fake_setup(vec![first, second]).await;
        setup
            .worker
            .attach("s1".into(), SwitchKind::Resumed, false)
            .await
            .unwrap();
        let _ = setup.drive().await;
        setup
            .worker
            .command(Command::FocusLine("line-2".into()))
            .await
            .unwrap();
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        setup
            .worker
            .command(Command::OpenLine {
                session_id: "s1".into(),
                projection_id: snapshot.projection_id,
                parent: "line-2".into(),
                at: 10,
                prompt: "side task".into(),
                title: None,
            })
            .await
            .unwrap();
        let _ = setup.drive().await;
        setup.worker.message(lagged()).await.unwrap();
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        assert_eq!(snapshot.focus, "line-2");
        assert_eq!(
            snapshot.side.as_ref().map(|side| side.id.as_str()),
            Some("line-4")
        );
        let texts: Vec<String> = snapshot.rows.iter().map(|row| row.text.clone()).collect();
        assert_ordered(&texts, &["B question", "B answer"]);
        let side_texts: Vec<String> = snapshot
            .side
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .map(|row| row.text.clone())
            .collect();
        assert_ordered(&side_texts, &["D question", "D answer"]);

        setup.disconnect().await;
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        assert_eq!(snapshot.focus, "line-2");
        assert_eq!(
            snapshot.side.as_ref().map(|side| side.id.as_str()),
            Some("line-4")
        );
        let texts: Vec<String> = snapshot.rows.iter().map(|row| row.text.clone()).collect();
        assert_ordered(&texts, &["B question", "B answer"]);
        let side_texts: Vec<String> = snapshot
            .side
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .map(|row| row.text.clone())
            .collect();
        assert_ordered(&side_texts, &["D question", "D answer"]);
        let requests = setup.daemon.requests.lock().unwrap().clone();
        let second_reads: Vec<_> = requests
            .iter()
            .filter(|request| request["connection"] == 1)
            .filter(|request| request["method"] == "session.history.display")
            .filter(|request| {
                request["params"]["branchId"] == json!("line-2")
                    || request["params"]["branchId"] == json!("line-4")
            })
            .cloned()
            .collect();
        assert!(
            second_reads
                .iter()
                .all(|request| request["params"]["after"].is_number()),
            "both visible lines are caught up by position: {second_reads:?}"
        );
        assert_eq!(
            requests
                .iter()
                .filter(|request| request["connection"] == 1)
                .filter(|request| request["method"] == "session.attach")
                .count(),
            1,
            "the reconnect attaches once"
        );
        setup
            .worker
            .command(Command::Submit {
                text: "to-b".into(),
                mode: crate::model::session::SubmitMode::Queue,
                line: "line-2".into(),
                session: Origin::Session("s1".into()),
            })
            .await
            .unwrap();
        let _ = setup.drive().await;
        assert_eq!(
            setup.submits().last().unwrap()["params"]["branchId"],
            json!("line-2")
        );
    }

    #[tokio::test]
    async fn an_unchanged_main_reconnect_keeps_the_side_branch_without_rereading_it() {
        let b_page = || {
            display_page(
                10,
                Some(7),
                vec![
                    consumed(7, "root-q"),
                    message(8, "b-q", "B question"),
                    applied(9, "b-q"),
                    text(10, "b-a", "B answer"),
                ],
            )
        };
        let mut first = with_display(FakePlan::new(
            "instance-1",
            attached(6, "main", 6),
            directory("main", vec![branch("main", None, None, 6)]),
        ));
        first.pages = vec![
            FakePage {
                branch: "main".into(),
                through: 6,
                catch_up: false,
                value: display_page(6, Some(1), vec![message(1, "root-q", "root")]),
            },
            FakePage {
                branch: "line-2".into(),
                through: 10,
                catch_up: false,
                value: b_page(),
            },
        ];
        first.permissions = vec![permission_reply("read-only")];

        let mut second = with_display(FakePlan::new(
            "instance-1",
            attached(6, "main", 6),
            directory(
                "main",
                vec![
                    branch("main", None, None, 6),
                    branch("line-2", Some("main"), Some(6), 10),
                ],
            ),
        ));
        second.pages = vec![
            display_caught_up("main", 6),
            display_caught_up("line-2", 10),
        ];
        second.permissions = vec![permission_reply("read-only")];

        let mut setup = fake_setup(vec![first, second]).await;
        setup
            .worker
            .attach("s1".into(), SwitchKind::Resumed, false)
            .await
            .unwrap();
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        setup
            .worker
            .command(Command::OpenLine {
                session_id: "s1".into(),
                projection_id: snapshot.projection_id,
                parent: "main".into(),
                at: 6,
                prompt: "side task".into(),
                title: None,
            })
            .await
            .unwrap();
        let _ = setup.drive().await;
        setup.disconnect().await;
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        assert_eq!(snapshot.focus, "main");
        assert_eq!(snapshot.default_branch_id, "main");
        let side = snapshot.side.as_ref().expect("side line");
        assert_eq!(side.id, "line-2");
        let side_texts: Vec<String> = side.rows.iter().map(|row| row.text.clone()).collect();
        assert_ordered(&side_texts, &["B question", "B answer"]);
        let requests = setup.daemon.requests.lock().unwrap().clone();
        let full_read = requests
            .iter()
            .filter(|request| request["connection"] == 1)
            .filter(|request| request["method"] == "session.history.display")
            .filter(|request| request["params"]["branchId"] == "line-2")
            .any(|request| request["params"]["through"].is_number());
        assert!(
            !full_read,
            "the unchanged default does not reread the side branch"
        );
        assert_eq!(
            requests
                .iter()
                .filter(|request| request["connection"] == 1)
                .filter(|request| request["method"] == "session.attach")
                .count(),
            1,
            "the reconnect attaches once"
        );
    }

    fn tool_call(sequence: u64, request: &str, call: &str) -> serde_json::Value {
        json!({
            "id": format!("call-{sequence}"),
            "sequence": sequence,
            "create_at": 2000,
            "type": "step",
            "name": "tool-use",
            "data": {
                "turn_id": "t2",
                "request_id": request,
                "call": {"id": call, "name": "bash", "input": {"command": "run"}}
            }
        })
    }

    fn exec_started_for(sequence: u64, task: &str, request: &str, call: &str) -> serde_json::Value {
        json!({
            "id": format!("exec-started-{sequence}"),
            "sequence": sequence,
            "create_at": 2000,
            "type": "exec",
            "name": "started",
            "data": {
                "turn_id": "t2",
                "request_id": request,
                "call_id": call,
                "task_id": task,
                "description": format!("run {task}"),
                "output_path": "/tmp/out"
            }
        })
    }

    fn collaboration_request_for(
        sequence: u64,
        id: &str,
        request: &str,
        call: &str,
    ) -> serde_json::Value {
        json!({
            "id": id,
            "sequence": sequence,
            "create_at": 2000,
            "type": "collaboration",
            "name": "request",
            "data": {
                "turn_id": "t2",
                "request_id": request,
                "call_id": call,
                "target": {"kind": "agent", "agent_id": "helper"},
                "prompt": "help"
            }
        })
    }

    fn finished_exec(
        event: &str,
        sequence: u64,
        task: &str,
        request: &str,
        call: &str,
    ) -> serde_json::Value {
        json!({
            "start": {
                "eventId": event,
                "sequence": sequence,
                "startedAt": 2000,
                "taskId": task,
                "turnId": "t2",
                "requestId": request,
                "callId": call,
                "description": format!("run {task}")
            },
            "endedAt": 2000,
            "end": {"task_id": task, "status": "completed", "result": {"content": "done"}}
        })
    }

    fn finished_delegation(event: &str, sequence: u64) -> serde_json::Value {
        json!({
            "start": {
                "eventId": event,
                "sequence": sequence,
                "startedAt": 2000,
                "request": {
                    "turn_id": "t2",
                    "request_id": "r-col",
                    "call_id": "c-col",
                    "target": {"kind": "agent", "agent_id": "helper"},
                    "prompt": "help"
                },
                "delivery": null
            },
            "endedAt": 2000,
            "result": {
                "request_event_id": event,
                "agent_id": "helper",
                "session_id": "member",
                "text": "done",
                "status": "completed"
            }
        })
    }

    #[tokio::test]
    async fn switching_back_to_a_cut_only_main_replays_its_tasks_and_card() {
        let mut first = with_display(FakePlan::new(
            "instance-1",
            attached(5, "line-1", 5),
            directory(
                "line-1",
                vec![
                    branch("main", None, None, 10),
                    branch("line-1", Some("main"), Some(2), 5),
                ],
            ),
        ));
        first.pages = vec![
            FakePage {
                branch: "line-1".into(),
                through: 5,
                catch_up: false,
                value: display_page(
                    5,
                    Some(1),
                    vec![consumed(3, "parent-q"), message(4, "a-only", "A only")],
                ),
            },
            FakePage {
                branch: "main".into(),
                through: 2,
                catch_up: false,
                value: display_page(
                    2,
                    Some(1),
                    vec![
                        message(1, "parent-q", "shared parent"),
                        applied(2, "parent-q"),
                    ],
                ),
            },
        ];
        first
            .features
            .extend(["session.exec.finished", "session.collaboration.finished"]);
        first
            .methods
            .extend(["session.exec.finished", "session.collaboration.finished"]);
        first.finished_tasks = vec![
            (
                "main",
                finished_exec("exec-started-1", 1, "task-out", "r-out", "c-out"),
            ),
            (
                "main",
                finished_exec("exec-started-7", 7, "task-in", "r-in", "c-in"),
            ),
        ];
        first.finished_delegations = vec![("main", finished_delegation("collab-1", 10))];
        first.permissions = vec![permission_reply("workspace-write")];

        let mut second = with_display(FakePlan::new(
            "instance-2",
            attached(10, "main", 10),
            directory("main", vec![branch("main", None, None, 10)]),
        ));
        second.pages = vec![
            display_caught_up("line-1", 5),
            display_caught_up("main", 10),
            FakePage {
                branch: "main".into(),
                through: 10,
                catch_up: false,
                value: display_page(
                    10,
                    Some(3),
                    vec![
                        message(4, "q-old", "old question"),
                        applied(5, "q-old"),
                        tool_call(6, "r-in", "c-in"),
                        exec_started_for(7, "task-in", "r-in", "c-in"),
                        exec_ended(8, "task-in"),
                        tool_call(9, "r-col", "c-col"),
                        collaboration_request_for(10, "collab-1", "r-col", "c-col"),
                    ],
                ),
            },
        ];
        second
            .features
            .extend(["session.exec.finished", "session.collaboration.finished"]);
        second
            .methods
            .extend(["session.exec.finished", "session.collaboration.finished"]);
        second.permissions = vec![permission_reply("read-only")];
        second.notices = vec![live_text_on("main", 11, "new answer")];

        let mut setup = fake_setup(vec![first, second]).await;
        setup.attach().await;
        let updates = setup.drive().await;
        let initial = setup.last_snapshot(&updates);
        for id in ["exec-started-1", "exec-started-7", "collab-1"] {
            assert!(
                initial.tasks.iter().any(|task| {
                    task.id == id && task.branch_id == "main" && task.finished.is_some()
                }),
                "the {id} task is finished before the disconnect: {:?}",
                initial.tasks
            );
        }
        assert!(
            initial
                .tasks
                .iter()
                .find(|task| task.id == "exec-started-1")
                .and_then(|task| task.dispatch.as_ref())
                .is_some_and(|dispatch| dispatch.sequence < 3),
            "the outer command starts before the first window: {:?}",
            initial.tasks
        );

        setup.disconnect().await;
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        assert_eq!(snapshot.focus, "main");
        let texts: Vec<String> = snapshot.rows.iter().map(|row| row.text.clone()).collect();
        assert_eq!(
            texts
                .iter()
                .filter(|text| text.as_str() == "old question")
                .count(),
            1,
            "the old body appears once: {texts:?}"
        );
        assert_eq!(
            texts
                .iter()
                .filter(|text| text.as_str() == "new answer")
                .count(),
            1,
            "the live body appears once: {texts:?}"
        );
        let old = texts
            .iter()
            .position(|text| text == "old question")
            .unwrap();
        let new = texts.iter().position(|text| text == "new answer").unwrap();
        assert!(old < new, "old then new: {texts:?}");
        for id in ["exec-started-1", "exec-started-7", "collab-1"] {
            assert!(
                snapshot.tasks.iter().any(|task| {
                    task.id == id && task.branch_id == "main" && task.finished.is_some()
                }),
                "the {id} task survives: {:?}",
                snapshot.tasks
            );
        }
        assert_eq!(
            snapshot
                .tasks
                .iter()
                .filter(|task| {
                    task.branch_id == "main" && matches!(task.kind, TaskKind::Command(_))
                })
                .count(),
            2,
            "each kept task appears once: {:?}",
            snapshot.tasks
        );
        let row = snapshot
            .rows
            .iter()
            .find(|row| {
                row.batch.as_deref() == Some("r-in") && row.call_id.as_deref() == Some("c-in")
            })
            .unwrap_or_else(|| panic!("the in-window tool row: {:#?}", snapshot.rows));
        assert_eq!(
            row.result_text.as_deref(),
            Some("done"),
            "the kept task still feeds its tool row: {:?}",
            row.result_text
        );
        assert_eq!(
            snapshot
                .rows
                .iter()
                .filter(|row| {
                    row.member.as_ref().is_some_and(|card| {
                        card.task.id == "collab-1" && card.task.finished.is_some()
                    })
                })
                .count(),
            1,
            "one finished collaboration card: {:#?}",
            snapshot.rows
        );
        assert_eq!(
            setup
                .daemon
                .requests
                .lock()
                .unwrap()
                .iter()
                .filter(|request| request["connection"] == 1)
                .filter(|request| request["method"] == "session.attach")
                .count(),
            1,
            "the reconnect attaches once"
        );
    }

    #[tokio::test]
    async fn a_question_answered_during_the_reconnect_does_not_return() {
        let mut first = with_display(FakePlan::new(
            "instance-1",
            attached(5, "line-1", 5),
            directory(
                "line-1",
                vec![
                    branch("main", None, None, 6),
                    branch("line-1", Some("main"), Some(2), 5),
                    branch("line-c", Some("main"), Some(2), 10),
                ],
            ),
        ));
        first.methods.push("session.question.pending");
        first.questions = vec![(10, vec![question_batch(9, "r-q", "c-ask")])];
        first.pages = vec![
            FakePage {
                branch: "line-1".into(),
                through: 5,
                catch_up: false,
                value: display_page(
                    5,
                    Some(1),
                    vec![consumed(3, "parent-q"), message(4, "a-only", "A only")],
                ),
            },
            FakePage {
                branch: "main".into(),
                through: 2,
                catch_up: false,
                value: display_page(
                    2,
                    Some(1),
                    vec![
                        message(1, "parent-q", "shared parent"),
                        applied(2, "parent-q"),
                    ],
                ),
            },
        ];
        first.models = vec![FakeReply::Value(model_reply("line-1", 5, "model-a"))];
        first.permissions = vec![permission_reply("read-only")];

        let mut second = with_display(FakePlan::new(
            "instance-1",
            attached(10, "line-c", 10),
            directory(
                "line-c",
                vec![
                    branch("main", None, None, 6),
                    branch("line-1", Some("main"), Some(2), 5),
                    branch("line-c", Some("main"), Some(2), 11),
                ],
            ),
        ));
        second.methods.push("session.question.pending");
        second.questions = vec![(10, vec![question_batch(9, "r-q", "c-ask")])];
        second.pages = vec![
            display_caught_up("line-1", 5),
            display_caught_up("main", 6),
            FakePage {
                branch: "line-c".into(),
                through: 11,
                catch_up: true,
                value: display_page(
                    11,
                    None,
                    vec![question_result(11, "r-q", "c-ask", "call-9", "answered")],
                ),
            },
            FakePage {
                branch: "line-c".into(),
                through: 11,
                catch_up: false,
                value: display_page(
                    11,
                    Some(1),
                    vec![
                        question_call(9, "r-q", "c-ask"),
                        question_result(11, "r-q", "c-ask", "call-9", "answered"),
                    ],
                ),
            },
            FakePage {
                branch: "line-c".into(),
                through: 10,
                catch_up: false,
                value: display_page(10, Some(1), vec![question_call(9, "r-q", "c-ask")]),
            },
            FakePage {
                branch: "main".into(),
                through: 2,
                catch_up: false,
                value: display_page(
                    2,
                    Some(1),
                    vec![message(1, "root-q", "shared parent"), applied(2, "root-q")],
                ),
            },
        ];
        second.models = vec![FakeReply::Value(model_reply("line-c", 11, "model-b"))];
        second.permissions = vec![permission_reply("read-only")];
        second.notices = vec![live_event(
            "line-c",
            question_result(11, "r-q", "c-ask", "call-9", "answered"),
        )];

        let mut setup = fake_setup(vec![first, second]).await;
        setup.attach().await;
        let _ = setup.drive().await;
        assert_eq!(
            setup.worker.projection.questions().len(),
            1,
            "the question is pending before the disconnect"
        );

        setup.disconnect().await;
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        assert_eq!(snapshot.focus, "line-c");
        assert!(
            snapshot.questions.is_empty(),
            "the answered question does not return: {:?}",
            snapshot.questions
        );
        let line = setup.worker.lines.get("line-c").expect("the focus line");
        assert!(
            line.projection.questions().is_empty(),
            "the line question list stays empty: {:?}",
            line.projection.questions()
        );
        assert_eq!(
            snapshot
                .rows
                .iter()
                .filter(|row| row.result_text.as_deref() == Some("answered"))
                .count(),
            1,
            "the answer result appears once: {:#?}",
            snapshot.rows
        );
        setup
            .worker
            .command(Command::Submit {
                text: "next".into(),
                mode: crate::model::session::SubmitMode::Queue,
                line: "line-c".into(),
                session: Origin::Session("s1".into()),
            })
            .await
            .unwrap();
        let _ = setup.drive().await;
        assert_eq!(
            setup.submits().last().unwrap()["params"]["branchId"],
            json!("line-c")
        );
        assert_eq!(
            setup
                .daemon
                .requests
                .lock()
                .unwrap()
                .iter()
                .filter(|request| request["connection"] == 1)
                .filter(|request| request["method"] == "session.attach")
                .count(),
            1,
            "the reconnect attaches once"
        );
    }

    #[tokio::test]
    async fn a_followed_reconnect_keeps_workflow_details_unread_lines_and_finished_tasks() {
        let mut first = with_display(FakePlan::new(
            "instance-1",
            attached(6, "main", 6),
            directory(
                "main",
                vec![
                    branch("main", None, None, 6),
                    branch("line-b", Some("main"), Some(2), 6),
                    branch("line-d", Some("main"), Some(2), 4),
                    branch("line-e", Some("main"), Some(2), 7),
                ],
            ),
        ));
        first.created = vec!["line-b".into()];
        first.pages = vec![
            FakePage {
                branch: "main".into(),
                through: 6,
                catch_up: false,
                value: display_page(6, Some(1), vec![message(1, "root-q", "root")]),
            },
            FakePage {
                branch: "line-b".into(),
                through: 6,
                catch_up: false,
                value: display_page(
                    6,
                    Some(1),
                    vec![
                        consumed(1, "root-q"),
                        message(2, "b-q", "B question"),
                        applied(3, "b-q"),
                        text(4, "b-a", "B answer"),
                    ],
                ),
            },
            FakePage {
                branch: "line-d".into(),
                through: 2,
                catch_up: false,
                value: display_page(
                    2,
                    Some(1),
                    vec![message(1, "d-q", "D question"), applied(2, "d-q")],
                ),
            },
        ];
        first
            .features
            .extend(["session.exec.finished", "session.collaboration.finished"]);
        first
            .methods
            .extend(["session.exec.finished", "session.collaboration.finished"]);
        first.features.push("workflow.status");
        first.methods.push("workflow.status");
        first.workflow = Some(workflow_run("run-r", "completed", 5));
        first.notices = vec![
            live_event("line-d", exec_started(5, "task-d")),
            live_event("line-d", exec_ended(6, "task-d")),
            live_text_on("line-e", 7, "E answer"),
        ];
        first.permissions = vec![permission_reply("read-only")];

        let mut ended = branch("line-d", Some("main"), Some(2), 4);
        ended["state"] = json!("ended");
        let mut second = with_display(FakePlan::new(
            "instance-2",
            attached(5, "line-c", 5),
            directory(
                "line-c",
                vec![
                    branch("main", None, None, 6),
                    branch("line-b", Some("main"), Some(2), 6),
                    branch("line-c", Some("main"), Some(2), 5),
                    ended,
                    branch("line-e", Some("main"), Some(2), 7),
                ],
            ),
        ));
        second.pages = vec![
            display_caught_up("main", 6),
            display_caught_up("line-b", 6),
            display_caught_up("line-d", 6),
            display_caught_up("line-e", 7),
            FakePage {
                branch: "line-c".into(),
                through: 5,
                catch_up: false,
                value: display_page(
                    5,
                    Some(1),
                    vec![
                        consumed(3, "root-q"),
                        message(4, "c-q", "C question"),
                        applied(5, "c-q"),
                    ],
                ),
            },
            FakePage {
                branch: "main".into(),
                through: 2,
                catch_up: false,
                value: display_page(
                    2,
                    Some(1),
                    vec![message(1, "root-q", "shared parent"), applied(2, "root-q")],
                ),
            },
        ];
        second
            .features
            .extend(["session.exec.finished", "session.collaboration.finished"]);
        second
            .methods
            .extend(["session.exec.finished", "session.collaboration.finished"]);
        second.features.push("workflow.status");
        second.methods.push("workflow.status");
        second.workflow = Some(workflow_run("run-r", "completed", 5));
        second.permissions = vec![permission_reply("read-only")];

        let mut setup = fake_setup(vec![first, second]).await;
        setup.attach().await;
        let _ = setup.drive().await;
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        setup
            .worker
            .command(Command::OpenLine {
                session_id: "s1".into(),
                projection_id: snapshot.projection_id,
                parent: "main".into(),
                at: 2,
                prompt: "side task".into(),
                title: None,
            })
            .await
            .unwrap();
        let _ = setup.drive().await;
        setup.worker.discover_workflows();
        let updates = setup.drive().await;
        let initial = setup.last_snapshot(&updates);
        assert!(
            setup
                .worker
                .projection
                .tasks()
                .iter()
                .any(|task| task.branch_id == "line-d"),
            "the hidden branch task is in the root projection: {:?}",
            setup.worker.projection.tasks()
        );
        assert!(
            initial.unread_lines.contains("line-e"),
            "the hidden reply is unread: {:?}",
            initial.unread_lines
        );
        assert!(
            initial.tasks.iter().any(|task| {
                task.id == "run-r" && task.branch_id == "main" && task.finished.is_some()
            }),
            "the completed workflow is listed: {:?}",
            initial.tasks
        );
        assert!(
            initial.tasks.iter().any(|task| {
                task.id == "exec-started-5" && task.branch_id == "line-d" && task.finished.is_some()
            }),
            "the hidden branch task is listed: {:?}",
            initial.tasks
        );

        setup.disconnect().await;
        let updates = setup.drive().await;
        let mut frames = 0;
        for update in &updates {
            let Update::Snapshot(snapshot) = update else {
                continue;
            };
            frames += 1;
            assert!(
                snapshot
                    .tasks
                    .iter()
                    .any(|task| task.id == "run-r" && task.finished.is_some()),
                "the workflow stays in every frame: {:?}",
                snapshot.tasks
            );
            assert!(
                snapshot
                    .tasks
                    .iter()
                    .any(|task| { task.id == "exec-started-5" && task.branch_id == "line-d" }),
                "the hidden branch task stays in every frame: {:?}",
                snapshot.tasks
            );
        }
        assert!(frames > 0, "the recovery publishes frames");

        let snapshot = setup.last_snapshot(&updates);
        assert_eq!(snapshot.focus, "line-c");
        assert_eq!(snapshot.default_branch_id, "line-c");
        let texts: Vec<String> = snapshot.rows.iter().map(|row| row.text.clone()).collect();
        assert_eq!(texts, vec!["shared parent", "C question"]);
        let side = snapshot.side.as_ref().expect("the side line stays");
        assert_eq!(side.id, "line-b");
        let side_texts: Vec<String> = side.rows.iter().map(|row| row.text.clone()).collect();
        assert_ordered(&side_texts, &["B question", "B answer"]);
        assert!(
            snapshot.unread_lines.contains("line-e"),
            "the unread reply survives: {:?}",
            snapshot.unread_lines
        );
        assert!(
            !snapshot.unread_lines.contains("line-b") && !snapshot.unread_lines.contains("line-c"),
            "the visible lines are read: {:?}",
            snapshot.unread_lines
        );
        assert!(
            snapshot.tasks.iter().any(|task| {
                task.id == "run-r" && task.branch_id == "main" && task.finished.is_some()
            }),
            "the completed workflow survives: {:?}",
            snapshot.tasks
        );
        assert!(
            snapshot.tasks.iter().any(|task| {
                task.id == "exec-started-5" && task.branch_id == "line-d" && task.finished.is_some()
            }),
            "the hidden branch task survives: {:?}",
            snapshot.tasks
        );
        let requests = setup.daemon.requests.lock().unwrap().clone();
        assert_eq!(
            requests
                .iter()
                .filter(|request| request["connection"] == 1)
                .filter(|request| request["method"] == "workflow.status")
                .count(),
            0,
            "a settled workflow is not polled on the new connection"
        );
        assert_eq!(
            requests
                .iter()
                .filter(|request| request["connection"] == 1)
                .filter(|request| request["method"] == "session.attach")
                .count(),
            1,
            "the reconnect attaches once"
        );
    }

    fn tool_origin_page() -> serde_json::Value {
        display_page(
            12,
            Some(7),
            vec![
                consumed(7, "root-q"),
                message(8, "b-q", "B question"),
                applied(9, "b-q"),
                tool_result(10, "r1", "c1", "first detail"),
                tool_result(11, "r2", "c2", "second detail"),
                tool_result(12, "r3", "c3", "third detail"),
            ],
        )
    }

    fn side_directory_with_a_long_line() -> serde_json::Value {
        directory(
            "line-1",
            vec![
                branch("main", None, None, 6),
                branch("line-1", Some("main"), Some(2), 5),
                branch("line-2", Some("main"), Some(6), 12),
            ],
        )
    }

    async fn queue_three_tool_origins(setup: &mut FakeSetup) {
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        for (request, call) in [("r1", "c1"), ("r2", "c2"), ("r3", "c3")] {
            setup
                .worker
                .command(Command::ToolOrigin {
                    session_id: "s1".into(),
                    projection_id: snapshot.projection_id,
                    branch_id: "line-2".into(),
                    request_id: request.into(),
                    call_id: call.into(),
                    inherited: false,
                })
                .await
                .unwrap();
        }
        assert_eq!(
            setup.worker.tool_origins.len(),
            3,
            "the expanded tools queue their detail reads"
        );
    }

    #[tokio::test]
    async fn a_stale_tool_origin_backlog_does_not_block_the_first_window() {
        let mut first = with_display(FakePlan::new(
            "instance-1",
            attached(5, "line-1", 5),
            side_directory_with_a_long_line(),
        ));
        first.pages = vec![
            FakePage {
                branch: "line-1".into(),
                through: 5,
                catch_up: false,
                value: display_page(
                    5,
                    Some(1),
                    vec![consumed(3, "parent-q"), message(4, "a-only", "A only")],
                ),
            },
            FakePage {
                branch: "main".into(),
                through: 2,
                catch_up: false,
                value: display_page(
                    2,
                    Some(1),
                    vec![
                        message(1, "parent-q", "shared parent"),
                        applied(2, "parent-q"),
                    ],
                ),
            },
            FakePage {
                branch: "line-2".into(),
                through: 12,
                catch_up: false,
                value: tool_origin_page(),
            },
        ];
        first.models = vec![FakeReply::Value(model_reply("line-1", 5, "model-a"))];
        first.permissions = vec![permission_reply("workspace-write")];

        let mut second = with_display(FakePlan::new(
            "instance-2",
            attached(12, "line-2", 12),
            directory(
                "line-2",
                vec![
                    branch("main", None, None, 6),
                    branch("line-2", Some("main"), Some(6), 12),
                ],
            ),
        ));
        second.pages = vec![
            display_caught_up("main", 6),
            display_caught_up("line-1", 5),
            display_caught_up("line-2", 12),
            FakePage {
                branch: "line-2".into(),
                through: 12,
                catch_up: false,
                value: tool_origin_page(),
            },
            FakePage {
                branch: "main".into(),
                through: 6,
                catch_up: false,
                value: display_page(
                    6,
                    Some(1),
                    vec![message(1, "root-q", "shared parent"), applied(2, "root-q")],
                ),
            },
        ];
        second.models = vec![FakeReply::Value(model_reply("line-2", 12, "model-b"))];
        second.permissions = vec![permission_reply("read-only")];

        let mut setup = fake_setup(vec![first, second]).await;
        setup.attach().await;
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        setup
            .worker
            .command(Command::OpenLine {
                session_id: "s1".into(),
                projection_id: snapshot.projection_id,
                parent: "main".into(),
                at: 6,
                prompt: "side task".into(),
                title: None,
            })
            .await
            .unwrap();
        queue_three_tool_origins(&mut setup).await;

        setup.disconnect().await;
        assert_eq!(
            setup.worker.tool_origins.len(),
            3,
            "the reconnect keeps the queued detail reads"
        );
        setup.worker.poll_task_history().await.unwrap();
        assert!(
            setup.worker.tool_origins.is_empty(),
            "one poll skips every stale detail read"
        );
        assert!(
            setup
                .worker
                .task_history_request
                .as_ref()
                .is_some_and(|request| {
                    request.branch_id == "line-2" && matches!(request.stage, ReadStage::History)
                }),
            "the first window of the new focus goes out in the same poll"
        );
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        assert_eq!(snapshot.focus, "line-2");
        let texts: Vec<String> = snapshot.rows.iter().map(|row| row.text.clone()).collect();
        let visible: Vec<&str> = texts
            .iter()
            .map(String::as_str)
            .filter(|text| !text.is_empty())
            .collect();
        assert_eq!(visible, vec!["shared parent", "B question"]);
        setup
            .worker
            .command(Command::Submit {
                text: "to-b".into(),
                mode: crate::model::session::SubmitMode::Queue,
                line: "line-2".into(),
                session: Origin::Session("s1".into()),
            })
            .await
            .unwrap();
        let _ = setup.drive().await;
        assert_eq!(
            setup.submits().last().unwrap()["params"]["branchId"],
            json!("line-2")
        );
    }

    #[tokio::test]
    async fn a_lagged_resync_clears_the_stale_tool_origin_backlog() {
        let mut plan = with_display(FakePlan::new(
            "instance-1",
            attached(5, "line-1", 5),
            side_directory_with_a_long_line(),
        ));
        plan.attaches = vec![attached(5, "line-1", 5), attached(12, "line-2", 12)];
        plan.directories = vec![
            side_directory_with_a_long_line(),
            directory(
                "line-2",
                vec![
                    branch("main", None, None, 6),
                    branch("line-2", Some("main"), Some(6), 12),
                ],
            ),
        ];
        plan.pages = vec![
            FakePage {
                branch: "line-1".into(),
                through: 5,
                catch_up: false,
                value: display_page(
                    5,
                    Some(1),
                    vec![consumed(3, "parent-q"), message(4, "a-only", "A only")],
                ),
            },
            FakePage {
                branch: "main".into(),
                through: 2,
                catch_up: false,
                value: display_page(
                    2,
                    Some(1),
                    vec![
                        message(1, "parent-q", "shared parent"),
                        applied(2, "parent-q"),
                    ],
                ),
            },
            FakePage {
                branch: "line-2".into(),
                through: 12,
                catch_up: false,
                value: tool_origin_page(),
            },
            FakePage {
                branch: "line-2".into(),
                through: 12,
                catch_up: false,
                value: tool_origin_page(),
            },
            FakePage {
                branch: "main".into(),
                through: 6,
                catch_up: false,
                value: display_page(
                    6,
                    Some(1),
                    vec![message(1, "root-q", "shared parent"), applied(2, "root-q")],
                ),
            },
        ];
        plan.models = vec![FakeReply::Value(model_reply("line-2", 12, "model-b"))];
        plan.permissions = vec![permission_reply("read-only"), permission_reply("read-only")];

        let mut setup = fake_setup(vec![plan]).await;
        setup.attach().await;
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        setup
            .worker
            .command(Command::OpenLine {
                session_id: "s1".into(),
                projection_id: snapshot.projection_id,
                parent: "main".into(),
                at: 6,
                prompt: "side task".into(),
                title: None,
            })
            .await
            .unwrap();
        queue_three_tool_origins(&mut setup).await;

        setup.worker.message(lagged()).await.unwrap();
        assert!(
            setup.worker.tool_origins.is_empty(),
            "the full rebuild drops the queued detail reads"
        );
        let reads: Vec<_> = setup
            .daemon
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request["connection"] == 0)
            .filter(|request| request["method"] == "session.history.display")
            .filter(|request| request["params"]["branchId"] == "line-2")
            .cloned()
            .collect();
        assert!(
            !reads.is_empty(),
            "the new focus reads its window instead of the old queue"
        );
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        assert_eq!(snapshot.focus, "line-2");
        let texts: Vec<String> = snapshot.rows.iter().map(|row| row.text.clone()).collect();
        let visible: Vec<&str> = texts
            .iter()
            .map(String::as_str)
            .filter(|text| !text.is_empty())
            .collect();
        assert_eq!(visible, vec!["shared parent", "B question"]);
    }

    #[tokio::test]
    async fn earlier_page_drop_resumes_after_reconnect_and_allows_further_scroll_up() {
        let initial_page = json!({
            "events": [
                message(11, "recent-q", "recent question"),
                applied(12, "recent-q"),
            ],
            "through": 12,
            "nextBefore": 11,
            "nextAfter": 12,
            "done": false,
        });
        let page_at = |seq: u64, id: &str, text_body: &str, next_before: u64, done: bool| {
            json!({
                "events": [
                    message(seq, id, text_body),
                    applied(seq + 1, id),
                ],
                "through": 12,
                "nextBefore": next_before,
                "nextAfter": seq + 1,
                "done": done,
            })
        };

        let mut first = FakePlan::new(
            "instance-1",
            attached(12, "main", 12),
            directory("main", vec![branch("main", None, None, 12)]),
        );
        first.pages = vec![FakePage {
            branch: "main".into(),
            through: 12,
            catch_up: false,
            value: initial_page,
        }];
        first.drop_when = Some(|request| {
            request["method"] == "session.history"
                && request["params"]["branchId"] == "main"
                && request["params"]["before"] == 11
        });

        let mut second = FakePlan::new(
            "instance-1",
            attached(12, "main", 12),
            directory("main", vec![branch("main", None, None, 12)]),
        );
        second.pages = vec![
            caught_up("main", 12),
            FakePage {
                branch: "main".into(),
                through: 12,
                catch_up: false,
                value: page_at(9, "q5", "page five", 9, false),
            },
            FakePage {
                branch: "main".into(),
                through: 12,
                catch_up: false,
                value: page_at(7, "q4", "page four", 7, false),
            },
            FakePage {
                branch: "main".into(),
                through: 12,
                catch_up: false,
                value: page_at(5, "q3", "page three", 5, false),
            },
            FakePage {
                branch: "main".into(),
                through: 12,
                catch_up: false,
                value: page_at(3, "q2", "page two", 3, false),
            },
            FakePage {
                branch: "main".into(),
                through: 12,
                catch_up: false,
                value: page_at(1, "q1", "page one", 1, true),
            },
        ];

        let mut setup = fake_setup(vec![first, second]).await;
        setup.attach().await;
        let updates = setup.drive().await;
        let initial = setup.last_snapshot(&updates);
        assert_eq!(initial.earlier, Earlier::Unread);

        setup.worker.earlier("main", true);
        let updates = setup.drive().await;
        assert_eq!(
            setup.daemon.connections(),
            2,
            "the earlier-page read dropped and reconnected"
        );
        let after_reconnect = setup.last_snapshot(&updates);
        let texts: Vec<String> = after_reconnect
            .rows
            .iter()
            .map(|row| row.text.clone())
            .collect();
        assert_ordered(
            &texts,
            &[
                "page two",
                "page three",
                "page four",
                "page five",
                "recent question",
            ],
        );
        assert_eq!(
            after_reconnect.earlier,
            Earlier::Unread,
            "scrolling up is no longer stuck in reading state"
        );

        setup.worker.earlier("main", true);
        let updates = setup.drive().await;
        let at_start = setup.last_snapshot(&updates);
        let texts: Vec<String> = at_start.rows.iter().map(|row| row.text.clone()).collect();
        assert_ordered(
            &texts,
            &[
                "page one",
                "page two",
                "page three",
                "page four",
                "page five",
                "recent question",
            ],
        );
        assert_eq!(at_start.earlier, Earlier::AtStart);
        let earlier_reads: Vec<u64> = setup
            .daemon
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| {
                request["connection"] == 1
                    && request["method"] == "session.history"
                    && request["params"]["branchId"] == "main"
            })
            .filter_map(|request| request["params"]["before"].as_u64())
            .collect();
        assert_eq!(earlier_reads, vec![11, 9, 7, 5, 3]);
    }

    #[tokio::test]
    async fn background_branch_drops_during_cut_and_inventory_recover_without_missing_new_turns() {
        for drop_stage in ["cut", "inventory"] {
            let mut first = FakePlan::new(
                "instance-1",
                attached(5, "line-1", 5),
                directory(
                    "line-1",
                    vec![
                        branch("main", None, None, 2),
                        branch("line-1", Some("main"), Some(2), 5),
                        branch("line-2", Some("main"), Some(2), 6),
                    ],
                ),
            );
            first.pages = vec![
                FakePage {
                    branch: "line-1".into(),
                    through: 5,
                    catch_up: false,
                    value: line_one_page(),
                },
                FakePage {
                    branch: "main".into(),
                    through: 2,
                    catch_up: false,
                    value: parent_page(),
                },
            ];
            first.models = vec![FakeReply::Value(model_reply("line-1", 5, "model-a"))];
            first.drop_when = Some(if drop_stage == "cut" {
                |request| {
                    request["method"] == "session.turn.get"
                        && request["params"]["branchId"] == "line-2"
                        && request["params"]["through"].is_null()
                }
            } else {
                |request| {
                    request["method"] == "session.input.pending"
                        && request["params"]["branchId"] == "line-2"
                }
            });

            let mut second = FakePlan::new(
                "instance-1",
                attached(5, "line-1", 5),
                directory(
                    "line-1",
                    vec![
                        branch("main", None, None, 2),
                        branch("line-1", Some("main"), Some(2), 5),
                        branch("line-2", Some("main"), Some(2), 10),
                    ],
                ),
            );
            second.pages = vec![
                caught_up("main", 2),
                caught_up("line-1", 5),
                FakePage {
                    branch: "line-2".into(),
                    through: 10,
                    catch_up: false,
                    value: line_two_page(),
                },
            ];
            second.models = vec![FakeReply::Value(model_reply("line-1", 5, "model-a"))];

            let mut setup = fake_setup(vec![first, second]).await;
            setup.attach().await;
            let updates = setup.drive().await;
            assert_eq!(
                setup.daemon.connections(),
                2,
                "{drop_stage}: dropped and reconnected once"
            );
            let snapshot = setup.last_snapshot(&updates);
            assert_eq!(
                snapshot.task_history_loading, 0,
                "{drop_stage}: background branch read finished after reconnect"
            );
            assert!(
                setup.worker.task_history["line-2"].done,
                "{drop_stage}: line-2 finished its read and status check"
            );
            assert_eq!(
                setup.worker.cursors.get("line-2"),
                Some(&10),
                "{drop_stage}: line-2 advanced to the post-reconnect head instead of stale cut"
            );

            setup
                .worker
                .message(Message::Notice {
                    method: "session.event".into(),
                    params: json!({
                        "sessionId": "s1",
                        "branchId": "line-2",
                        "event": text(11, "r-new", "fresh background turn"),
                    }),
                })
                .await
                .unwrap();
            assert_eq!(
                setup.worker.cursors.get("line-2"),
                Some(&11),
                "{drop_stage}: new live turns on line-2 apply immediately"
            );

            setup
                .worker
                .command(Command::FocusLine("line-2".into()))
                .await
                .unwrap();
            let updates = setup.drive().await;
            let focused = setup.last_snapshot(&updates);
            assert_eq!(focused.focus, "line-2");
            let texts: Vec<String> = focused.rows.iter().map(|row| row.text.clone()).collect();
            assert!(
                texts.iter().any(|text| text == "B only"),
                "{drop_stage}: focusing line-2 shows its messages: {texts:?}"
            );
        }
    }

    #[tokio::test]
    async fn focusing_branch_dropped_during_initial_inventory_rereads_new_turns() {
        let mut first = FakePlan::new(
            "instance-1",
            attached(5, "line-1", 5),
            directory(
                "line-1",
                vec![
                    branch("main", None, None, 2),
                    branch("line-1", Some("main"), Some(2), 5),
                ],
            ),
        );
        first.pages = vec![
            FakePage {
                branch: "line-1".into(),
                through: 5,
                catch_up: false,
                value: line_one_page(),
            },
            FakePage {
                branch: "main".into(),
                through: 2,
                catch_up: false,
                value: parent_page(),
            },
            FakePage {
                branch: "line-2".into(),
                through: 6,
                catch_up: false,
                value: page(
                    6,
                    vec![message(5, "b-early", "B early"), applied(6, "b-early")],
                ),
            },
        ];
        first.models = vec![FakeReply::Value(model_reply("line-1", 5, "model-a"))];
        first.drop_when = Some(|request| {
            request["method"] == "session.input.pending"
                && request["params"]["branchId"] == "line-2"
        });

        let mut second = FakePlan::new(
            "instance-1",
            attached(5, "line-1", 5),
            directory(
                "line-1",
                vec![
                    branch("main", None, None, 2),
                    branch("line-1", Some("main"), Some(2), 5),
                    branch("line-2", Some("main"), Some(2), 10),
                ],
            ),
        );
        second.pages = vec![
            caught_up("main", 2),
            caught_up("line-1", 5),
            FakePage {
                branch: "line-2".into(),
                through: 10,
                catch_up: true,
                value: page(
                    10,
                    vec![
                        message(9, "b-after", "B after drop"),
                        applied(10, "b-after"),
                    ],
                ),
            },
        ];
        second.models = vec![FakeReply::Value(model_reply("line-1", 5, "model-a"))];

        let mut setup = fake_setup(vec![first, second]).await;
        setup.attach().await;
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        setup
            .worker
            .command(Command::OpenLine {
                session_id: "s1".into(),
                projection_id: snapshot.projection_id,
                parent: "main".into(),
                at: 2,
                prompt: "side work".into(),
                title: None,
            })
            .await
            .unwrap();
        let updates = setup.drive().await;
        assert_eq!(setup.daemon.connections(), 2);
        let snapshot = setup.last_snapshot(&updates);
        assert!(setup.worker.task_history["line-2"].done);
        assert_eq!(setup.worker.cursors.get("line-2"), Some(&10));
        let side = snapshot.side.expect("side panel stays open");
        let texts: Vec<String> = side.rows.iter().map(|row| row.text.clone()).collect();
        assert_ordered(&texts, &["B early", "B after drop"]);
    }

    #[tokio::test]
    async fn focusing_cut_only_root_loads_its_messages_and_earlier_pages() {
        let root_recent = json!({
            "events": [
                message(3, "mid-q", "root middle"),
                applied(4, "mid-q"),
                message(5, "late-q", "root latest"),
                applied(6, "late-q"),
            ],
            "through": 6,
            "nextBefore": 3,
            "nextAfter": 6,
            "done": false,
        });
        let root_older = json!({
            "events": [
                message(1, "parent-q", "root oldest"),
                applied(2, "parent-q"),
            ],
            "through": 6,
            "nextBefore": 1,
            "nextAfter": 2,
            "done": true,
        });

        let mut plan = FakePlan::new(
            "instance-1",
            attached(5, "line-1", 5),
            directory(
                "line-1",
                vec![
                    branch("main", None, None, 6),
                    branch("line-1", Some("main"), Some(2), 5),
                ],
            ),
        );
        plan.pages = vec![
            FakePage {
                branch: "line-1".into(),
                through: 5,
                catch_up: false,
                value: line_one_page(),
            },
            FakePage {
                branch: "main".into(),
                through: 2,
                catch_up: false,
                value: parent_page(),
            },
            FakePage {
                branch: "main".into(),
                through: 6,
                catch_up: false,
                value: root_recent,
            },
            FakePage {
                branch: "main".into(),
                through: 6,
                catch_up: false,
                value: root_older,
            },
        ];
        plan.models = vec![FakeReply::Value(model_reply("line-1", 5, "model-a"))];

        let mut setup = fake_setup(vec![plan]).await;
        setup.attach().await;
        assert!(
            setup.worker.task_history["main"].done
                && !setup.worker.task_history["main"].window_complete,
            "main only read its cut position while off screen"
        );

        setup
            .worker
            .command(Command::FocusLine("main".into()))
            .await
            .unwrap();
        let immediate: Vec<Update> = setup.receiver.try_iter().collect();
        let immediate_snapshot = setup.last_snapshot(&immediate);
        assert_eq!(immediate_snapshot.focus, "main");
        assert!(
            !immediate_snapshot.history_complete,
            "switching to cut-only root marks history loading until its messages arrive"
        );

        let updates = setup.drive().await;
        let focused = setup.last_snapshot(&updates);
        assert!(focused.history_complete);
        let texts: Vec<String> = focused.rows.iter().map(|row| row.text.clone()).collect();
        assert_ordered(&texts, &["root middle", "root latest"]);
        assert_eq!(focused.earlier, Earlier::Unread);

        setup.worker.earlier("main", true);
        let updates = setup.drive().await;
        assert!(
            !updates.iter().any(|update| matches!(
                update,
                Update::Notice(text) if text == "Beginning of conversation"
            )),
            "older root messages load instead of reporting Beginning of conversation"
        );
        let with_older = setup.last_snapshot(&updates);
        let texts: Vec<String> = with_older.rows.iter().map(|row| row.text.clone()).collect();
        assert_ordered(&texts, &["root oldest", "root middle", "root latest"]);
        assert_eq!(with_older.earlier, Earlier::AtStart);

        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        worker.session_id = "s1".into();
        worker.default_branch = "line-1".into();
        worker.focus = "line-1".into();
        worker.discover_branch("main");
        worker.task_history_request = Some(HistoryRequest {
            id: 9,
            session_id: "s1".into(),
            branch_id: "main".into(),
            current: true,
            stage: ReadStage::Cut,
        });
        worker
            .command(Command::FocusLine("main".into()))
            .await
            .unwrap();
        assert!(
            !worker.task_history_request.as_ref().unwrap().current,
            "switching to root invalidates an in-flight cut read"
        );
        worker
            .message(Message::Response {
                id: 9,
                result: Ok(json!({"branchId": "main", "through": 6})),
            })
            .await
            .unwrap();
        assert!(!worker.task_history["main"].cut);
        assert!(!worker.task_history["main"].window_complete);
        worker.poll_task_history().await.unwrap();
        assert!(matches!(
            worker
                .task_history_request
                .as_ref()
                .map(|request| (request.branch_id.as_str(), &request.stage)),
            Some(("main", ReadStage::History))
        ));
    }

    #[tokio::test]
    async fn session_switch_cut_off_by_disconnect_completes_and_accepts_submits() {
        let mut s1_and_drop_resume = FakePlan::new(
            "instance-1",
            attached(5, "main", 5),
            directory("main", vec![branch("main", None, None, 5)]),
        );
        s1_and_drop_resume.attaches = vec![attached(5, "main", 5), attached(3, "main", 3)];
        s1_and_drop_resume.directories = vec![
            directory("main", vec![branch("main", None, None, 5)]),
            directory("main", vec![branch("main", None, None, 3)]),
        ];
        s1_and_drop_resume.pages = vec![FakePage {
            branch: "main".into(),
            through: 5,
            catch_up: false,
            value: page(
                5,
                vec![message(1, "s1-q", "session one"), applied(2, "s1-q")],
            ),
        }];
        s1_and_drop_resume.drop_when = Some(|request| {
            request["method"] == "session.branches" && request["params"]["sessionId"] == "s2"
        });

        let mut s2_recovered = FakePlan::new(
            "instance-1",
            attached(3, "main", 3),
            directory("main", vec![branch("main", None, None, 3)]),
        );
        s2_recovered.pages = vec![FakePage {
            branch: "main".into(),
            through: 3,
            catch_up: false,
            value: page(
                3,
                vec![message(1, "s2-q", "session two"), applied(2, "s2-q")],
            ),
        }];

        let mut setup = fake_setup(vec![s1_and_drop_resume, s2_recovered]).await;
        setup
            .worker
            .attach("s1".into(), SwitchKind::Resumed, false)
            .await
            .unwrap();
        let mut screen_session = String::new();
        for update in setup.drive().await {
            if let Update::Switched { session_id, .. } = update {
                screen_session = session_id;
            }
        }
        assert_eq!(screen_session, "s1");

        let error = setup
            .worker
            .command(Command::Resume("s2".into()))
            .await
            .expect_err("drop during session.branches interrupts /resume");
        assert!(client::is_reconnectable_error(&error));
        for update in setup.receiver.try_iter() {
            if let Update::Switched { session_id, .. } = update {
                screen_session = session_id;
            }
        }
        assert_eq!(
            screen_session, "s1",
            "screen has not switched before reconnect completes"
        );

        setup.recover(error).await;
        let updates = setup.drive().await;
        let mut switched_kind = None;
        for update in &updates {
            if let Update::Switched {
                session_id, kind, ..
            } = update
            {
                screen_session = session_id.clone();
                switched_kind = Some(*kind);
            }
        }
        assert_eq!(screen_session, "s2");
        assert_eq!(switched_kind, Some(SwitchKind::Resumed));
        assert!(
            updates
                .iter()
                .any(|update| matches!(update, Update::Reconnected { .. })),
            "reconnect finishes after completing the switch"
        );

        let submit = Command::Submit {
            text: "hello s2".into(),
            mode: crate::model::session::SubmitMode::Queue,
            line: "main".into(),
            session: Origin::Session(screen_session.clone()),
        };
        let accepted = setup
            .worker
            .typed_command(submit)
            .expect("next message matches the switched session");
        setup.worker.command(accepted).await.unwrap();
        let submitted = setup.submits();
        let last = submitted.last().expect("message submitted to s2");
        assert_eq!(last["params"]["sessionId"], json!("s2"));
        assert_eq!(last["params"]["branchId"], json!("main"));

        let mut fork_drop_attach = FakePlan::new(
            "instance-1",
            attached(5, "main", 5),
            directory("main", vec![branch("main", None, None, 5)]),
        );
        fork_drop_attach.forked = Some("s3");
        fork_drop_attach.pages = vec![FakePage {
            branch: "main".into(),
            through: 5,
            catch_up: false,
            value: page(
                5,
                vec![message(1, "s1-q", "session one"), applied(2, "s1-q")],
            ),
        }];
        fork_drop_attach.drop_when = Some(|request| {
            request["method"] == "session.attach" && request["params"]["sessionId"] == "s3"
        });

        let mut fork_drop_branches = FakePlan::new(
            "instance-1",
            attached(4, "main", 4),
            directory("main", vec![branch("main", None, None, 4)]),
        );
        fork_drop_branches.drop_when = Some(|request| {
            request["method"] == "session.branches" && request["params"]["sessionId"] == "s3"
        });

        let mut fork_recovered = FakePlan::new(
            "instance-1",
            attached(4, "main", 4),
            directory("main", vec![branch("main", None, None, 4)]),
        );
        fork_recovered.pages = vec![FakePage {
            branch: "main".into(),
            through: 4,
            catch_up: false,
            value: page(
                4,
                vec![message(1, "s3-q", "forked session"), applied(2, "s3-q")],
            ),
        }];

        let mut setup =
            fake_setup(vec![fork_drop_attach, fork_drop_branches, fork_recovered]).await;
        setup
            .worker
            .attach("s1".into(), SwitchKind::Resumed, false)
            .await
            .unwrap();
        let updates = setup.drive().await;
        let snapshot = setup.last_snapshot(&updates);
        let mut screen_session = String::new();
        for update in updates {
            if let Update::Switched { session_id, .. } = update {
                screen_session = session_id;
            }
        }
        assert_eq!(screen_session, "s1");

        let error = setup
            .worker
            .command(Command::Fork {
                session_id: "s1".into(),
                projection_id: snapshot.projection_id,
                at: 2,
            })
            .await
            .expect_err("drop during session.attach interrupts fork switch");
        assert!(client::is_reconnectable_error(&error));

        setup.recover(error).await;
        let updates = setup.drive().await;
        assert_eq!(
            setup.daemon.connections(),
            3,
            "fork switch survived consecutive drops on attach and branches"
        );
        let mut switched_kind = None;
        for update in &updates {
            if let Update::Switched {
                session_id, kind, ..
            } = update
            {
                screen_session = session_id.clone();
                switched_kind = Some(*kind);
            }
        }
        assert_eq!(screen_session, "s3");
        assert_eq!(switched_kind, Some(SwitchKind::Forked));

        let submit = Command::Submit {
            text: "hello s3".into(),
            mode: crate::model::session::SubmitMode::Queue,
            line: "main".into(),
            session: Origin::Session(screen_session),
        };
        let accepted = setup
            .worker
            .typed_command(submit)
            .expect("next message matches the forked session");
        setup.worker.command(accepted).await.unwrap();
        let submitted = setup.submits();
        let last = submitted.last().expect("message submitted to s3");
        assert_eq!(last["params"]["sessionId"], json!("s3"));
    }
}
