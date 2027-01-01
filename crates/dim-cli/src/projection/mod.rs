use dim_agent_types::{
    BranchCreateAt, BranchCreateFailedData, BranchSource, CollaborationDelivery,
    CollaborationOutcome, CollaborationTarget, ContentBlock, ContextCompactionResult, ExecStatus,
    InputMode, InsufficientSpacePartName, Message, MessageContent, MessagePart, ModelFailure,
    ModelFailureKind, ModelOutputOutcome, ROOT_BRANCH_ID, ReplacementParts, ToolContent,
    ToolResult, TurnOutcome, UserInput, markup,
};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use dim_agent_capabilities::agent_loop::steer::REPLACED_BY_STEER;

use crate::model::shell::ShellRun;
use crate::model::view::{
    ApprovalView, CompactionDetail, CompactionDetailState, CompactionPart, CompactionPartSize,
    CompactionState, CompactionView, Dispatch, FailureDetail, LineCut, LineState, LineView,
    MemberCard, MemberConversationState, MemberTarget, PlanRecovery, QueuedInput, RetryView,
    RowKind, RowTone, TaskFinish, TaskKind, TaskOutcome, TaskTarget, TaskView, ToolReviewBadge,
    TurnEnd, ViewRow, ViewSnapshot, WorkflowAction, WorkflowView,
};
use crate::wire::{
    ActivityState, Event, EventContent, Progress, ReportState, WorkflowEvent, WorkflowEventKind,
    WorkflowPage, WorkflowRun, WorkflowState, WorkflowStatus,
};

pub(crate) mod report;
mod tags;
mod thinking;

use tags::{ScanState, Scanner};

struct RowScan {
    raw: String,
    scanner: Scanner,
    shown_answer: usize,
    shown_thought: usize,
    excerpt: thinking::Excerpt,
}

struct OpenThought {
    index: usize,
    written: String,
    live: String,
    live_chars: u64,
    excerpt: thinking::Excerpt,
    started_at: Option<u64>,
    part_id: Option<String>,
}

#[derive(Default)]
pub struct Projection {
    owner: String,
    lines: Vec<LineView>,
    creation_failed: HashMap<String, LineState>,
    messages: HashMap<String, HashMap<String, u64>>,
    withdrawals: HashMap<String, HashMap<String, u64>>,
    incomplete: HashSet<String>,
    cuts: HashMap<String, u64>,
    rows: Vec<Arc<ViewRow>>,
    assistant_rows: HashMap<String, usize>,
    scan_rows: HashMap<String, RowScan>,
    text_rows: HashMap<String, (String, u64)>,
    candidates: HashSet<String>,
    fragments: HashSet<String>,
    started: HashSet<String>,
    turn_started: bool,
    text_closes: HashMap<String, u64>,
    thinking_rows: HashMap<String, OpenThought>,
    thinking_characters: HashMap<String, u64>,
    tool_rows: HashMap<(String, String), usize>,
    compaction_rows: HashMap<u64, usize>,
    running: bool,
    approvals: Vec<ApprovalView>,
    pub questions: crate::model::question::Pending,
    inputs: Vec<dim_agent_types::PendingInput>,
    input_rows: HashMap<String, usize>,
    tasks: Vec<TaskView>,
    call_positions: HashMap<(String, String), u32>,
    background: HashMap<TaskTarget, (String, String)>,
    ended: Option<(u64, TurnEnd)>,
    showed: HashSet<String>,
    showed_thinking: HashSet<String>,
    thinking_seq: u64,
    shown_failure: Option<String>,
    retry: Option<RetryView>,
    cards: HashMap<String, usize>,
    agent_names: HashMap<String, String>,
    agents_read: std::collections::HashSet<String>,
    pub goal: Option<crate::model::goal::Goal>,
}

fn non_empty_title(title: Option<&str>) -> Option<String> {
    title
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(str::to_owned)
}

fn first_line(text: &str) -> String {
    text.lines().next().unwrap_or_default().trim().to_owned()
}

impl Projection {
    pub fn for_branch(branch: &str) -> Self {
        Self {
            owner: branch.to_owned(),
            ..Self::default()
        }
    }

    fn owns(&self, branch_id: &str) -> bool {
        branch_id
            == if self.owner.is_empty() {
                ROOT_BRANCH_ID
            } else {
                &self.owner
            }
    }

    pub fn reset_root_transcript(&mut self) {
        *self = Self {
            owner: self.owner.clone(),
            lines: std::mem::take(&mut self.lines),
            creation_failed: std::mem::take(&mut self.creation_failed),
            messages: std::mem::take(&mut self.messages),
            withdrawals: std::mem::take(&mut self.withdrawals),
            incomplete: std::mem::take(&mut self.incomplete),
            cuts: std::mem::take(&mut self.cuts),
            approvals: std::mem::take(&mut self.approvals),
            questions: std::mem::take(&mut self.questions),
            tasks: std::mem::take(&mut self.tasks),
            call_positions: std::mem::take(&mut self.call_positions),
            background: std::mem::take(&mut self.background),
            agent_names: std::mem::take(&mut self.agent_names),
            agents_read: std::mem::take(&mut self.agents_read),
            ..Self::default()
        };
    }

    pub fn line_event(&mut self, parent: &str, event: &Event) {
        match &event.content {
            EventContent::Input(data) if data.user.is_some() => {
                self.messages
                    .entry(parent.to_owned())
                    .or_default()
                    .entry(event.id.clone())
                    .or_insert(event.sequence);
            }
            EventContent::InputDeleted(data) => {
                let withdrawals = self.withdrawals.entry(parent.to_owned()).or_default();
                withdrawals
                    .entry(data.input_id.clone())
                    .and_modify(|at| *at = (*at).min(event.sequence))
                    .or_insert(event.sequence);
            }
            EventContent::BranchCreate(data) => {
                let title = non_empty_title(data.title.as_deref());
                let purpose = first_line(&data.prompt);
                let sequence = match data.at {
                    BranchCreateAt::Sequence { sequence } => sequence,
                    BranchCreateAt::Create {} => event.sequence,
                };
                self.cuts.insert(data.branch.clone(), sequence);
                let cut = self
                    .cut_count(parent, sequence)
                    .map(|messages| LineCut { sequence, messages });
                if let Some(line) = self.lines.iter_mut().find(|line| line.id == data.branch) {
                    if line.parent.is_none() {
                        line.parent = Some(parent.to_owned());
                    }
                    line.title = title.or_else(|| line.title.take());
                    if line.purpose.is_empty() && !purpose.is_empty() {
                        line.purpose = purpose;
                    }
                    line.branch_point = Some(sequence);
                    line.cut = line.cut.or(cut);
                    if let Some(state) = self.creation_failed.get(&data.branch) {
                        line.state = state.clone();
                    }
                } else {
                    self.lines.push(LineView {
                        id: data.branch.clone(),
                        parent: Some(parent.to_owned()),
                        title,
                        purpose,
                        state: self
                            .creation_failed
                            .get(&data.branch)
                            .cloned()
                            .unwrap_or(LineState::Waiting),
                        running: None,
                        branch_point: Some(sequence),
                        cut,
                    });
                }
            }
            EventContent::BranchCreateFailed(data) => {
                let branch = match data {
                    BranchCreateFailedData::Failed { branch, .. }
                    | BranchCreateFailedData::Cancelled { branch, .. } => branch,
                };
                let state = if data.retryable() {
                    LineState::CreationInterrupted
                } else {
                    LineState::CreationFailed
                };
                self.creation_failed.insert(branch.clone(), state.clone());
                if let Some(line) = self.lines.iter_mut().find(|line| line.id == *branch) {
                    line.state = state;
                }
            }
            EventContent::BranchEnded(data) => {
                let state = match (&data.source, &data.ancestor) {
                    (_, Some(ancestor)) => LineState::EndedWith(ancestor.clone()),
                    (BranchSource::Tool { .. }, None) => LineState::EndedItself,
                    (BranchSource::Host { .. } | BranchSource::User { .. }, None) => {
                        LineState::EndedByOperation
                    }
                };
                if let Some(line) = self.lines.iter_mut().find(|line| line.id == data.branch) {
                    line.state = state;
                }
            }
            _ => {}
        }
    }

    fn cut_count(&self, branch: &str, sequence: u64) -> Option<usize> {
        if self.incomplete.contains(branch) {
            return None;
        }
        let inherited = match self.lines.iter().find(|line| line.id == branch) {
            Some(line) => self.cut_count(line.parent.as_deref()?, *self.cuts.get(branch)?)?,
            None if branch == ROOT_BRANCH_ID => 0,
            None => return None,
        };
        let own = self.messages.get(branch).map_or(0, |messages| {
            messages
                .iter()
                .filter(|(id, at)| {
                    **at <= sequence
                        && self
                            .withdrawals
                            .get(branch)
                            .and_then(|withdrawals| withdrawals.get(*id))
                            .is_none_or(|withdrawn| *withdrawn > sequence)
                })
                .count()
        });
        Some(inherited + own)
    }

    pub fn missing_history(&mut self, branch: &str) {
        if self.incomplete.insert(branch.to_owned()) {
            for index in 0..self.lines.len() {
                if self.counts(index, branch) {
                    self.lines[index].cut = None;
                }
            }
        }
        if !self.owns(branch) {
            return;
        }
        let fragments: Vec<String> = self.candidates.iter().cloned().collect();
        for row_id in fragments {
            self.candidates.remove(&row_id);
            self.fragments.insert(row_id.clone());
            self.ungroup(&row_id);
        }
    }

    fn counts(&self, index: usize, branch: &str) -> bool {
        let mut parent = self.lines[index].parent.as_deref();
        while let Some(id) = parent {
            if id == branch {
                return true;
            }
            parent = self
                .lines
                .iter()
                .find(|line| line.id == id)
                .and_then(|line| line.parent.as_deref());
        }
        false
    }

    pub fn whole_history(&mut self, branch: &str) {
        if self.incomplete.remove(branch) {
            self.resolve_cuts();
        }
        if !self.owns(branch) {
            return;
        }
        let proven: Vec<String> = self
            .candidates
            .iter()
            .chain(self.fragments.iter())
            .cloned()
            .collect();
        self.candidates.clear();
        self.fragments.clear();
        for row_id in proven {
            self.rescan(&row_id);
        }
    }

    fn resolve_cuts(&mut self) {
        for index in 0..self.lines.len() {
            if self.lines[index].cut.is_some() {
                continue;
            }
            let parent = self.lines[index].parent.clone();
            let sequence = self.cuts.get(&self.lines[index].id).copied();
            if let (Some(parent), Some(sequence)) = (parent, sequence)
                && let Some(messages) = self.cut_count(&parent, sequence)
            {
                self.lines[index].cut = Some(LineCut { sequence, messages });
            }
        }
    }

    pub fn apply(&mut self, branch_id: &str, event: &Event) {
        self.fold(branch_id, event, false);
    }

    pub fn replay(&mut self, branch_id: &str, event: &Event) {
        self.fold(branch_id, event, true);
    }

    fn fold(&mut self, branch_id: &str, event: &Event, replayed: bool) {
        match &event.content {
            EventContent::ToolCall(data) => {
                self.questions
                    .asked(branch_id, &event.id, &data.request_id, &data.calls);
                if data.calls.len() > 1 {
                    for (position, call) in data.calls.iter().enumerate() {
                        self.call_positions
                            .insert((data.request_id.clone(), call.id.clone()), position as u32);
                    }
                }
                if self.owns(branch_id) {
                    if let Some(parent) = &event.parent_call_id {
                        if !self
                            .tool_rows
                            .contains_key(&(data.request_id.clone(), parent.clone()))
                        {
                            return;
                        }
                        for call in &data.calls {
                            if self
                                .tool_rows
                                .contains_key(&(data.request_id.clone(), call.id.clone()))
                            {
                                continue;
                            }
                            let row_id = serde_json::to_string(&(&data.request_id, &call.id))
                                .expect("tool identity is JSON");
                            let index = self.push(row_id, RowKind::ToolCall, String::new());
                            let row = self.row(index);
                            row.call_id = Some(call.id.clone());
                            row.tool_lookup_done = true;
                            row.tool_name = Some(call.name.clone());
                            row.tool_input = Some(Value::Object(call.input.clone()));
                            row.batch = Some(data.request_id.clone());
                            row.parent_call_id = Some(parent.clone());
                            row.pending = true;
                            self.tool_rows
                                .insert((data.request_id.clone(), call.id.clone()), index);
                        }
                    }
                    for call in data
                        .calls
                        .iter()
                        .filter(|call| call.name == crate::model::question::TOOL)
                    {
                        if let Some(index) = self
                            .tool_rows
                            .get(&(data.request_id.clone(), call.id.clone()))
                            .copied()
                        {
                            self.row(index).parked = true;
                        }
                    }
                }
            }
            EventContent::ToolResult(data) => {
                self.questions.answered(branch_id, data);
            }
            _ => {}
        }
        self.line_event(branch_id, event);
        if !self.owns(branch_id)
            && !matches!(
                &event.content,
                EventContent::ExecStarted(_)
                    | EventContent::ExecEnded(_)
                    | EventContent::CollaborationRequest(_)
                    | EventContent::CollaborationDelivered(_)
                    | EventContent::CollaborationResult(_)
            )
        {
            return;
        }
        let sequence = event.sequence;
        match &event.content {
            EventContent::Input(data) => {
                if let Some(user) = &data.user {
                    self.inputs.push(dim_agent_types::PendingInput {
                        input_id: event.id.clone(),
                        sequence,
                        mode: data.effective_mode(),
                        user: Some(user.clone()),
                        applied: false,
                        has_raw_blocks: Some(!data.blocks.is_empty()),
                        references: data.references.clone(),
                    });
                } else if let Some(text) = data.blocks.iter().find_map(|block| {
                    let dim_agent_types::InputBlock::Raw { text, .. } = block;
                    ShellRun::parse(text).is_some().then(|| text.clone())
                }) {
                    self.push(format!("user-{sequence}"), RowKind::Shell, text);
                } else if let Some(body) = data.blocks.iter().find_map(|block| {
                    let dim_agent_types::InputBlock::Raw { text, .. } = block;
                    hook_follow_up(text)
                }) {
                    self.push(format!("follow-up-{sequence}"), RowKind::HookFollowUp, body);
                } else if let Some(row) = data.blocks.iter().find_map(|block| {
                    let dim_agent_types::InputBlock::Raw { text, .. } = block;
                    branch_notice(text, data.mode)
                }) {
                    self.push(format!("line-{sequence}"), RowKind::Status, row);
                }
            }
            EventContent::InputApplied(data) => {
                if let Some(input) = self
                    .inputs
                    .iter_mut()
                    .find(|input| input.input_id == data.input_id && !input.applied)
                {
                    input.applied = true;
                    let input = input.clone();
                    self.push_user(
                        &input.input_id,
                        sequence,
                        input.sequence,
                        input.user.as_ref().expect("visible input"),
                    );
                }
            }
            EventContent::InputDeleted(data) => {
                self.inputs.retain(|input| input.input_id != data.input_id);
                if let Some(index) = self.input_rows.remove(&data.input_id) {
                    self.row(index).pending = false;
                }
            }
            EventContent::BranchCreate(data) => {
                let id = data.branch.get(..8).unwrap_or(&data.branch);
                let label = crate::model::view::line_label(data.title.as_deref(), &data.prompt);
                let mut text = match label {
                    Some(label) => label.to_owned(),
                    None => format!("line {id}"),
                };
                let at = match data.at {
                    BranchCreateAt::Sequence { sequence } => sequence,
                    BranchCreateAt::Create {} => sequence,
                };
                if let Some(message) = self.rows.iter().find(|row| row.cut == Some(at)) {
                    let first = message.text.lines().next().unwrap_or_default();
                    let mut quoted: String = first.chars().take(40).collect();
                    if quoted.len() < first.len() {
                        quoted.push('…');
                    }
                    text.push_str(&format!(" · before “{quoted}”"));
                }
                if label.is_some() {
                    text.push_str(&format!(" · {id}"));
                }
                let index = self.push(format!("opened-{sequence}"), RowKind::Status, text);
                self.row(index).line = Some(data.branch.clone());
            }
            EventContent::BranchEnd(data) => {
                let issuer = match (&data.source, &data.ancestor) {
                    (_, Some(ancestor)) => format!("with {ancestor}"),
                    (BranchSource::Tool { .. }, None) => "itself".into(),
                    (BranchSource::Host { .. } | BranchSource::User { .. }, None) => {
                        "an operation".into()
                    }
                };
                self.push(
                    format!("end-{sequence}"),
                    RowKind::Status,
                    format!("This line ended ({issuer})"),
                );
            }
            EventContent::ExecStarted(data) => {
                self.exec_started(branch_id, data, &event.id, event.sequence, event.create_at)
            }
            EventContent::ExecEnded(data) => {
                self.exec_ended(branch_id, data, event.create_at, replayed)
            }
            EventContent::CollaborationRequest(data) => self.delegation_started(
                branch_id,
                data,
                &event.id,
                event.sequence,
                event.create_at,
                None,
            ),
            EventContent::CollaborationDelivered(data) => {
                self.delegation_delivered(branch_id, data, event.create_at, replayed)
            }
            EventContent::CollaborationResult(data) => {
                self.delegation_result(branch_id, data, event.create_at, replayed);
                if !self.owns(branch_id) {
                    self.retain_tasks();
                    return;
                }
                let (kind, text, tone) = match &data.outcome {
                    CollaborationOutcome::Completed => {
                        (RowKind::MemberResult, data.text.clone(), None)
                    }
                    CollaborationOutcome::Failed { reason } => (
                        RowKind::Status,
                        format!("agent failed: {reason}"),
                        Some(RowTone::Danger),
                    ),
                    CollaborationOutcome::Cancelled { reason } => {
                        (RowKind::Status, format!("agent cancelled: {reason}"), None)
                    }
                };
                let label = self
                    .tasks
                    .iter()
                    .find(|task| task.branch_id == branch_id && task.id == data.request_event_id)
                    .map(|task| match &task.agent {
                        Some(agent) => format!("{} · {agent}", task.label),
                        None => task.label.clone(),
                    });
                let index = self.push(format!("agent-{}", data.request_event_id), kind, text);
                let row = self.row(index);
                row.tone = tone;
                if kind == RowKind::MemberResult {
                    row.display = label;
                }
            }
            EventContent::ModelStart(data) => {
                self.started.insert(data.request_id.clone());
            }
            EventContent::Thinking(data) | EventContent::SettledThinking(data, _) => {
                self.started.insert(data.request_id.clone());
                *self
                    .thinking_characters
                    .entry(data.request_id.clone())
                    .or_default() += data.delta.chars().count() as u64;
                self.showed.insert(data.request_id.clone());
                self.showed_thinking.remove(&data.request_id);
                if self.replaced_thought(&data.request_id, &event.id) {
                    self.discard_thinking(&data.request_id);
                }
                let first_thinking = self
                    .thinking_rows
                    .get(&data.request_id)
                    .is_none_or(|thought| thought.written.is_empty());
                if first_thinking {
                    self.close_assistant(&data.request_id);
                }
                let index = self.open_thinking(&data.request_id);
                let thought = self
                    .thinking_rows
                    .get_mut(&data.request_id)
                    .expect("opened above");
                let first = thought.written.is_empty();
                thought.started_at.get_or_insert(event.create_at);
                if first && !event.id.is_empty() {
                    thought.part_id = Some(event.id.clone());
                }
                thought.written.push_str(&data.delta);
                thought.live.clear();
                thought.live_chars = 0;
                thought.excerpt.push(&data.delta);
                let excerpt = thought.excerpt.text();
                let text = thought.written.clone();
                let row = self.row(index);
                write_text(row, text);
                row.display = Some(excerpt);
                if first {
                    row.provisional_id = Some(std::mem::replace(
                        &mut row.row_id,
                        format!("thinking-{}", event.id),
                    ));
                }
                if let EventContent::SettledThinking(_, closed_at) = &event.content {
                    self.close_thinking(&data.request_id, *closed_at);
                }
            }
            EventContent::Text(data) => {
                self.showed.insert(data.request_id.clone());
                self.showed_thinking.remove(&data.request_id);
                if self.empty_thought(&data.request_id) {
                    self.discard_thinking(&data.request_id);
                } else {
                    self.close_thinking(&data.request_id, event.create_at);
                }
                let mut fresh = false;
                let mut fragment = false;
                let index = match self.assistant_rows.get(&data.request_id) {
                    Some(index) => *index,
                    None => {
                        let block = self.text_closes.get(&data.request_id).copied().unwrap_or(0);
                        let ordinal = assistant_row_id(&data.request_id, block);
                        let row_id = if event.id.is_empty() {
                            ordinal.clone()
                        } else {
                            format!("assistant-{}", event.id)
                        };
                        let index =
                            self.push(row_id.clone(), RowKind::StreamingAssistant, String::new());
                        self.row(index).streaming = true;
                        if row_id != ordinal {
                            self.row(index).provisional_id = Some(ordinal);
                        }
                        if block == 0
                            && !self.turn_started
                            && !self.started.contains(&data.request_id)
                        {
                            if self.incomplete.contains(branch_id) {
                                fragment = true;
                            } else {
                                self.candidates.insert(row_id.clone());
                            }
                        }
                        self.assistant_rows.insert(data.request_id.clone(), index);
                        self.text_rows
                            .insert(row_id, (data.request_id.clone(), block));
                        fresh = true;
                        index
                    }
                };
                let row_id = self.rows[index].row_id.clone();
                if let Some(state) = self.scan_rows.get_mut(&row_id) {
                    state.raw.push_str(&data.delta);
                    state.scanner.advance(data.delta.as_bytes());
                } else if fresh {
                    let mut scanner = Scanner::default();
                    scanner.advance(data.delta.as_bytes());
                    if scanner.split(false).state != ScanState::Literal {
                        self.scan_rows.insert(
                            row_id.clone(),
                            RowScan {
                                raw: data.delta.clone(),
                                scanner,
                                shown_answer: 0,
                                shown_thought: 0,
                                excerpt: thinking::Excerpt::default(),
                            },
                        );
                    }
                }
                if self.scan_rows.contains_key(&row_id) {
                    self.apply_scan(&row_id, false, false);
                    if self
                        .scan_rows
                        .get(&row_id)
                        .is_some_and(|state| state.scanner.split(false).state == ScanState::Literal)
                    {
                        self.scan_rows.remove(&row_id);
                    }
                } else {
                    self.row(index).text.push_str(&data.delta);
                }
                if fragment {
                    self.fragments.insert(row_id.clone());
                    self.ungroup(&row_id);
                }
            }
            EventContent::ToolUse(data) => {
                self.started.insert(data.request_id.clone());
                self.showed.insert(data.request_id.clone());
                self.showed_thinking.remove(&data.request_id);
                if self.empty_thought(&data.request_id) {
                    self.discard_thinking(&data.request_id);
                } else {
                    self.close_thinking(&data.request_id, event.create_at);
                }
                self.close_assistant(&data.request_id);
                let row_id = serde_json::to_string(&(&data.request_id, &data.call.id))
                    .expect("tool identity is JSON");
                let index = self.push(row_id, RowKind::ToolCall, String::new());
                let row = self.row(index);
                row.call_id = Some(data.call.id.clone());
                row.tool_lookup_done = true;
                row.tool_name = Some(data.call.name.clone());
                row.tool_input = Some(Value::Object(data.call.input.clone()));
                row.batch = Some(data.request_id.clone());
                row.pending = true;
                self.tool_rows
                    .insert((data.request_id.clone(), data.call.id.clone()), index);
            }
            EventContent::ToolUseStart(data) => {
                self.started.insert(data.request_id.clone());
                if self.empty_thought(&data.request_id) {
                    self.discard_thinking(&data.request_id);
                    if self.showed_thinking.remove(&data.request_id) {
                        self.showed.remove(&data.request_id);
                    }
                } else {
                    self.close_thinking(&data.request_id, event.create_at);
                }
                self.close_assistant(&data.request_id);
            }
            EventContent::ToolCompleted(data) => {
                self.started.insert(data.request_id.clone());
                self.complete_tool(&data.request_id, &data.call_id, &data.result, true);
            }
            EventContent::ToolResult(data) => {
                self.started.insert(data.request_id.clone());
                for result in &data.results {
                    self.complete_tool(
                        &data.request_id,
                        &result.call_id,
                        &result.result,
                        event.parent_call_id.is_none(),
                    );
                }
            }
            EventContent::CompactionStart(_) => {
                let index = self.push(
                    format!("compaction-{sequence}"),
                    RowKind::Compaction,
                    String::new(),
                );
                self.row(index).compaction = Some(CompactionView {
                    detail: None,
                    state: CompactionState::Running,
                    text: String::new().into(),
                    missing_sections: Vec::new(),
                    insufficient: Vec::new(),
                });
                self.compaction_rows.insert(sequence, index);
            }
            EventContent::Compaction(data) => {
                self.finish_compaction(sequence, data.start, compaction_view(&data.outcome));
            }
            EventContent::CompactionSummary(data) => {
                self.finish_compaction(
                    sequence,
                    data.start,
                    CompactionView {
                        state: CompactionState::completed(&data.strategy),
                        detail: Some(CompactionDetail {
                            event_id: event.id.clone(),
                            sequence,
                            state: CompactionDetailState::Unloaded,
                        }),
                        text: String::new().into(),
                        missing_sections: data.missing_sections.clone(),
                        insufficient: compaction_sizes(data.insufficient_space.as_ref()),
                    },
                );
            }
            EventContent::ModelEnd(data) => {
                self.started.insert(data.request_id.clone());
                self.turn_started = true;
                let replaced = self.empty_thought(&data.request_id)
                    && match &data.outcome {
                        ModelOutputOutcome::Failed {
                            failure: Some(failure),
                            ..
                        } => {
                            failure.retried
                                && self
                                    .thinking_rows
                                    .get(&data.request_id)
                                    .and_then(|thought| thought.part_id.as_ref())
                                    != failure.thinking_part_id.as_ref()
                        }
                        ModelOutputOutcome::Cancelled { reason } => reason == REPLACED_BY_STEER,
                        _ => false,
                    };
                if replaced {
                    self.discard_thinking(&data.request_id);
                    if self.showed_thinking.remove(&data.request_id) {
                        self.showed.remove(&data.request_id);
                    }
                }
                self.thinking_characters.remove(&data.request_id);
                let incomplete = self.showed.remove(&data.request_id);
                self.showed_thinking.remove(&data.request_id);
                self.close_thinking(&data.request_id, event.create_at);
                self.close_assistant(&data.request_id);
                self.retry = None;
                if let ModelOutputOutcome::Failed {
                    error,
                    presentation,
                    failure,
                    budget,
                } = &data.outcome
                    && budget.is_none()
                {
                    let plan = presentation
                        .as_ref()
                        .and_then(PlanRecovery::from_presentation);
                    let line = match (presentation, failure, plan) {
                        (_, Some(failure), Some(plan)) => {
                            use crate::ui::i18n::t;
                            let mut text = if incomplete {
                                format!("{} ", t("The response above is incomplete."))
                            } else {
                                String::new()
                            };
                            text.push_str(t(match plan {
                                PlanRecovery::Exhausted => "This period's credits are used up.",
                                PlanRecovery::Expired => "Your plan has expired.",
                                PlanRecovery::NoSubscription => "No active plan.",
                                PlanRecovery::RenewOrUpgrade => "The plan or available credits do not cover this request. Run /usage for details.",
                            }));
                            Some((text, Some(failure_detail(failure, Some(plan)))))
                        }
                        (Some(presentation), _, _) => {
                            Some((presentation_line(presentation, error), None))
                        }
                        (None, Some(failure), _) => Some((
                            failure_line(failure, incomplete),
                            Some(failure_detail(failure, None)),
                        )),
                        (None, None, _) if budget.is_none() => {
                            Some((format!("model failed: {error}"), None))
                        }
                        (None, None, _) => None,
                    };
                    if let Some((text, detail)) = line {
                        self.push_error(text, detail);
                        self.shown_failure = Some(error.clone());
                    }
                }
            }
            EventContent::TurnStart(_) => {
                self.turn_started = true;
            }
            EventContent::TurnEnd(data) => {
                self.turn_started = true;
                let open: Vec<String> = self.thinking_rows.keys().cloned().collect();
                for request_id in open {
                    self.close_thinking(&request_id, event.create_at);
                }
                self.turn_end(sequence, &data.outcome);
            }
            EventContent::InputConsumed(data) => {
                self.inputs.retain(|input| input.input_id != data.input_id);
                if let Some(index) = self.input_rows.remove(&data.input_id) {
                    self.row(index).pending = false;
                }
            }
            EventContent::AutoReviewDecision(data) => {
                if let Some(call_id) = data.call_id.as_deref()
                    && let Some(index) = self
                        .tool_rows
                        .iter()
                        .find_map(|((_, call), index)| (call == call_id).then_some(*index))
                {
                    let badge = match data.outcome.as_str() {
                        "allow" => Some(ToolReviewBadge::AutoApproved),
                        "deny" => Some(ToolReviewBadge::AutoDenied),
                        _ => None,
                    };
                    self.row(index).review = badge;
                }
            }
            EventContent::Configuration(_)
            | EventContent::ToolCall(_)
            | EventContent::BranchStart(_)
            | EventContent::BranchDefault(_)
            | EventContent::SessionForked(_)
            | EventContent::BranchCreateFailed(_)
            | EventContent::BranchEnded(_)
            | EventContent::PermissionChanged(_)
            | EventContent::InputWithdraw(_)
            | EventContent::ModelUsage(_)
            | EventContent::ToolStart(_)
            | EventContent::Compact
            | EventContent::StopInterrupt
            | EventContent::Other => {}
        }
        if matches!(
            &event.content,
            EventContent::ExecStarted(_)
                | EventContent::ExecEnded(_)
                | EventContent::CollaborationRequest(_)
                | EventContent::CollaborationDelivered(_)
                | EventContent::CollaborationResult(_)
        ) {
            self.retain_tasks();
        }
    }

    fn turn_end(&mut self, sequence: u64, outcome: &TurnOutcome) {
        let shown = self.shown_failure.take();
        let end = match outcome {
            TurnOutcome::Failed { error } => {
                if shown.as_deref() != Some(error.as_str()) {
                    self.push_error(format!("turn failed: {error}"), None);
                }
                TurnEnd::Failed
            }
            TurnOutcome::Cancelled { reason } => {
                if reason == crate::model::view::INTERRUPT_REASON {
                    let index = self.push(
                        format!("interrupted-{sequence}"),
                        RowKind::Status,
                        reason.clone(),
                    );
                    self.row(index).tone = Some(RowTone::Warning);
                }
                self.push(
                    format!("stopped-{sequence}"),
                    RowKind::Status,
                    "stopped".into(),
                );
                TurnEnd::Cancelled
            }
            TurnOutcome::Completed { .. } => TurnEnd::Completed,
        };
        self.ended = Some((sequence, end));
    }

    pub fn active_output(&mut self, output: &dim_agent_types::ActiveOutput) {
        self.thinking_characters
            .insert(output.request_id.clone(), output.thinking_characters);
    }

    pub fn set_running(&mut self, running: bool) {
        self.running = running;
    }

    fn push_user(&mut self, input_id: &str, sequence: u64, submitted: u64, user: &UserInput) {
        let text = user_text(&user.content);
        let kind = if ShellRun::parse(&text).is_some() {
            RowKind::Shell
        } else {
            RowKind::UserMessage
        };
        let index = self.push(format!("user-{sequence}"), kind, text);
        let row_id = self.rows[index].row_id.clone();
        let row = self.row(index);
        row.cut = Some(submitted.saturating_sub(1));
        row.display = user_display(&user.content);
        row.pending = kind == RowKind::UserMessage;
        if row.pending {
            self.input_rows.insert(input_id.to_owned(), index);
        }
        for (at, body) in hook_contexts(&user.content).into_iter().enumerate() {
            let hook = self.push(format!("hook-{sequence}-{at}"), RowKind::HookContext, body);
            self.row(hook).parent_row = Some(row_id.clone());
        }
    }

    fn user_queue(&self) -> impl Iterator<Item = &dim_agent_types::PendingInput> {
        self.inputs
            .iter()
            .filter(|input| input.mode != InputMode::Steer && input.has_raw_blocks == Some(false))
    }

    pub fn held_input(&self, input_id: &str) -> Option<(u64, &UserInput)> {
        let input = self
            .user_queue()
            .find(|input| input.input_id == input_id && !input.applied)?;
        Some((input.sequence, input.user.as_ref()?))
    }

    pub fn add_approval(&mut self, approval: ApprovalView) {
        if self.approvals.iter().any(|existing| {
            existing.branch_id == approval.branch_id && existing.request_id == approval.request_id
        }) {
            return;
        }
        if let Some(index) = self
            .tool_rows
            .iter()
            .find_map(|((_, call), index)| (call == &approval.request_id).then_some(*index))
        {
            self.row(index).parked = true;
        }
        self.approvals.push(approval);
    }

    pub fn approval_always(&self, branch_id: &str, request_id: &str) -> Option<String> {
        self.approvals
            .iter()
            .find(|approval| approval.branch_id == branch_id && approval.request_id == request_id)?
            .always
            .clone()
    }

    pub fn member_approval(
        &mut self,
        branch_id: &str,
        request_id: &str,
        detail: Option<
            Result<
                dim_agent_types::MemberApprovalDescriptorView,
                crate::model::member_approval::DetailError,
            >,
        >,
    ) {
        if let Some(approval) = self
            .approvals
            .iter_mut()
            .find(|approval| approval.branch_id == branch_id && approval.request_id == request_id)
        {
            approval.member = detail;
        }
    }

    pub fn remove_approval(&mut self, branch_id: &str, request_id: &str) {
        self.approvals.retain(|approval| {
            approval.branch_id != branch_id || approval.request_id != request_id
        });
    }

    pub fn clear_approvals(&mut self) {
        self.approvals.clear();
    }

    pub fn running(&self) -> bool {
        self.running
    }

    pub fn snapshot(&self) -> ViewSnapshot {
        let mut pending: Vec<_> = self.user_queue().collect();
        pending.sort_by_key(|input| (!input.applied, input.sequence));
        let queued = pending
            .into_iter()
            .filter_map(|input| {
                let user = input.user.as_ref()?;
                Some(QueuedInput {
                    id: input.input_id.clone(),
                    text: user_text(&user.content),
                    display: user_display(&user.content),
                    held: !input.applied,
                    recallable: !input.applied && recallable(&user.content),
                })
            })
            .collect();
        ViewSnapshot {
            rows: self.rows.clone(),
            running: self.running,
            approvals: self.approvals.clone(),
            questions: self.questions.calls().cloned().collect(),
            queued,
            tasks: self.tasks.clone(),
            pending_agent_names: self.unnamed_agents(),
            ended: self.ended,
            goal: self.goal.clone(),
            retry: self.retry.clone(),
            ..ViewSnapshot::default()
        }
    }

    pub fn exec_started(
        &mut self,
        branch_id: &str,
        data: &dim_agent_types::ExecStartedData,
        event_id: &str,
        sequence: u64,
        started_at: u64,
    ) {
        let target = TaskTarget {
            branch_id: branch_id.to_owned(),
            task_id: data.task_id.clone(),
        };
        if self
            .tasks
            .iter()
            .any(|task| task.branch_id == branch_id && task.id == event_id)
        {
            if self.owns(branch_id) {
                self.background
                    .insert(target, (data.request_id.clone(), data.call_id.clone()));
            }
            return;
        }

        let command = self
            .rows
            .iter()
            .find(|row| {
                row.call_id.as_deref() == Some(data.call_id.as_str())
                    && row.batch.as_deref() == Some(data.request_id.as_str())
            })
            .and_then(|row| row.tool_input.as_ref()?.get("command")?.as_str())
            .filter(|command| !command.is_empty())
            .unwrap_or(data.description.as_str())
            .to_owned();
        self.tasks.push(TaskView {
            id: event_id.to_owned(),
            branch_id: branch_id.to_owned(),
            kind: TaskKind::Command(target.clone()),
            label: data.title.as_ref().unwrap_or(&command).clone(),
            command: Some(command),
            agent: None,
            agent_id: None,
            started_at,
            dispatch: Some(Dispatch {
                position: self.call_position(&data.request_id, &data.call_id),
                request_id: data.request_id.clone(),
                call_id: data.call_id.clone(),
                sequence,
            }),
            finished: None,
        });
        self.background
            .insert(target, (data.request_id.clone(), data.call_id.clone()));
    }
    pub fn delegation_started(
        &mut self,
        branch_id: &str,
        data: &dim_agent_types::CollaborationRequestData,
        event_id: &str,
        sequence: u64,
        started_at: u64,
        position: Option<u32>,
    ) {
        self.adopt_position(branch_id, event_id, position);

        let (agent, agent_id) = match &data.target {
            CollaborationTarget::Agent { agent_id }
            | CollaborationTarget::Member { agent_id, .. } => (
                self.agent_names.get(agent_id).unwrap_or(agent_id).clone(),
                (!agent_id.contains(':')).then(|| agent_id.clone()),
            ),
            CollaborationTarget::Temporary { profile } => (profile.name.clone(), None),
        };
        let position = position.or_else(|| self.call_position(&data.request_id, &data.call_id));
        let starting = || TaskView {
            id: event_id.to_owned(),
            branch_id: branch_id.to_owned(),
            kind: TaskKind::Member(MemberTarget::Starting),
            label: data
                .title
                .clone()
                .unwrap_or_else(|| data.prompt.lines().next().unwrap_or("").to_owned()),
            command: None,
            agent: Some(agent.clone()),
            agent_id: agent_id.clone(),
            started_at,
            dispatch: Some(Dispatch {
                position,
                request_id: data.request_id.clone(),
                call_id: data.call_id.clone(),
                sequence,
            }),
            finished: None,
        };
        let known = self
            .tasks
            .iter()
            .position(|task| task.branch_id == branch_id && task.id == event_id);
        if self.owns(branch_id)
            && let Some(index) = self
                .tool_rows
                .get(&(data.request_id.clone(), data.call_id.clone()))
                .copied()
            && self.rows[index].batch.as_deref() == Some(data.request_id.as_str())
            && self.rows[index].member.is_none()
        {
            let task = known
                .map(|index| self.tasks[index].clone())
                .unwrap_or_else(&starting);
            self.row(index).member = Some(Box::new(MemberCard {
                task,
                prompt: data.prompt.clone(),
                model: None,
                activity: None,
                observation: None,
            }));
            self.cards.insert(event_id.to_owned(), index);
        }
        if known.is_none() {
            self.tasks.push(starting());
        }
        self.retain_tasks();
    }
    fn exec_ended(
        &mut self,
        branch_id: &str,
        data: &dim_agent_types::ExecEndedData,
        at: u64,
        replayed: bool,
    ) {
        let target = TaskTarget {
            branch_id: branch_id.to_owned(),
            task_id: data.task_id.clone(),
        };
        if let Some(task) = self
            .tasks
            .iter_mut()
            .find(|task| matches!(&task.kind, TaskKind::Command(at) if at == &target))
        {
            task.finished = Some(TaskFinish {
                at,
                status: match data.status {
                    ExecStatus::Completed => "Completed",
                    ExecStatus::Failed => "Failed",
                    ExecStatus::Cancelled => "Cancelled",
                },
                outcome: match data.status {
                    ExecStatus::Completed => TaskOutcome::Completed,
                    ExecStatus::Failed => TaskOutcome::Failed,
                    ExecStatus::Cancelled => TaskOutcome::Stopped,
                },
                replayed,
                text: result_text(&data.result),
                exit_code: data
                    .result
                    .structured_content
                    .as_ref()
                    .and_then(|value| value.get("exitCode"))
                    .and_then(Value::as_i64),
            });
        }
        if let Some((request_id, call_id)) = self.background.remove(&target)
            && self.owns(branch_id)
            && let Some(index) = self.rows.iter().position(|row| {
                row.call_id.as_deref() == Some(call_id.as_str())
                    && row.batch.as_deref() == Some(request_id.as_str())
            })
        {
            let row = self.row(index);
            row.result_is_error =
                data.status != ExecStatus::Completed || data.result.is_error == Some(true);
            row.result_text = Some(result_text(&data.result));
            row.exit_code = data
                .result
                .structured_content
                .as_ref()
                .and_then(|value| value.get("exitCode"))
                .and_then(Value::as_i64);
        }
    }

    fn delegation_result(
        &mut self,
        branch_id: &str,
        data: &dim_agent_types::CollaborationResultData,
        at: u64,
        replayed: bool,
    ) {
        let (status, outcome, text) = match &data.outcome {
            CollaborationOutcome::Completed => {
                ("Completed", TaskOutcome::Completed, data.text.clone())
            }
            CollaborationOutcome::Failed { reason } => (
                "Failed",
                TaskOutcome::Failed,
                format!("{reason}\n{}", data.text),
            ),
            CollaborationOutcome::Cancelled { reason } => (
                "Cancelled",
                TaskOutcome::Stopped,
                format!("{reason}\n{}", data.text),
            ),
        };
        let finish = TaskFinish {
            at,
            status,
            outcome,
            replayed,
            text,
            exit_code: None,
        };
        if let Some(task) = self.tasks.iter_mut().find(|task| {
            task.branch_id == branch_id
                && task.id == data.request_event_id
                && matches!(task.kind, TaskKind::Member(_))
        }) {
            task.finished = Some(finish.clone());
        }
        if let Some(card) = self.card(branch_id, &data.request_event_id) {
            card.task.finished = Some(finish);
        }
    }

    pub fn finished_exec(&mut self, branch: &str, task: &dim_agent_types::FinishedExec) {
        self.pending_exec(branch, &task.start);
        if self.tasks.iter().any(|known| {
            known.branch_id == branch && known.id == task.start.event_id && known.finished.is_some()
        }) {
            return;
        }
        self.exec_ended(branch, &task.end, task.ended_at, true);
        self.retain_tasks();
    }

    pub fn finished_delegation(
        &mut self,
        branch: &str,
        request: &dim_agent_types::FinishedDelegation,
    ) {
        let start = &request.start;
        self.delegation_started(
            branch,
            &start.request,
            &start.event_id,
            start.sequence,
            start.started_at,
            start.position,
        );
        self.refresh_result_labels();
        if self.tasks.iter().any(|known| {
            known.branch_id == branch && known.id == start.event_id && known.finished.is_some()
        }) {
            return;
        }
        if let Some(delivery) = &start.delivery {
            self.delegation_delivered(
                branch,
                &dim_agent_types::CollaborationDeliveredData {
                    op_event_id: start.event_id.clone(),
                    delivery: delivery.clone(),
                },
                if request.result.is_some() {
                    start.started_at
                } else {
                    request.ended_at
                },
                true,
            );
        }
        if let Some(result) = &request.result {
            self.delegation_result(branch, result, request.ended_at, true);
        }
        self.retain_tasks();
    }

    pub fn delegation_delivered(
        &mut self,
        branch_id: &str,
        data: &dim_agent_types::CollaborationDeliveredData,
        started_at: u64,
        replayed: bool,
    ) {
        let starting = |task: &TaskView| {
            task.branch_id == branch_id
                && task.id == data.op_event_id
                && task.finished.is_none()
                && task.kind == TaskKind::Member(MemberTarget::Starting)
        };
        if let CollaborationDelivery::Ok { agent_id, .. } = &data.delivery
            && !agent_id.contains(':')
            && let Some(task) = self.tasks.iter().find(|task| starting(task))
            && task.agent_id.is_none()
            && let Some(name) = &task.agent
        {
            self.name_agents(
                HashMap::from([(agent_id.clone(), name.clone())]),
                Vec::new(),
            );
        }
        let delivered_name = match &data.delivery {
            CollaborationDelivery::Ok { agent_id, .. } => {
                Some(self.agent_names.get(agent_id).unwrap_or(agent_id).clone())
            }
            CollaborationDelivery::Error { .. } => None,
        };
        let update = |task: &mut TaskView| match &data.delivery {
            CollaborationDelivery::Ok {
                agent_id,
                session_id,
                ..
            } => {
                task.kind = TaskKind::Member(if agent_id.contains(':') {
                    MemberTarget::Provider
                } else {
                    MemberTarget::Session(session_id.clone())
                });
                if task.agent_id.is_some() {
                    task.agent = delivered_name.clone();
                    task.agent_id = (!agent_id.contains(':')).then(|| agent_id.clone());
                }
            }
            CollaborationDelivery::Error { error } => {
                task.agent_id = None;
                task.finished = Some(TaskFinish {
                    at: started_at,
                    status: "Failed",
                    outcome: TaskOutcome::Failed,
                    replayed,
                    text: serde_json::to_value(error)
                        .expect("typed delivery error serializes")
                        .as_str()
                        .expect("typed delivery error is a string")
                        .to_owned(),
                    exit_code: None,
                });
            }
        };
        if let Some(task) = self.tasks.iter_mut().find(|task| starting(task)) {
            update(task);
        }
        if let Some(card) = self.card(branch_id, &data.op_event_id)
            && starting(&card.task)
        {
            update(&mut card.task);
        }
    }

    pub fn pending_exec(&mut self, branch: &str, task: &dim_agent_types::PendingExec) {
        if self.adopt_position(branch, &task.event_id, task.position) {
            return;
        }
        let target = TaskTarget {
            branch_id: branch.into(),
            task_id: task.task_id.clone(),
        };
        self.tasks.push(TaskView {
            id: task.event_id.clone(),
            branch_id: branch.into(),
            kind: TaskKind::Command(target.clone()),
            label: task.title.as_ref().unwrap_or(&task.description).clone(),
            command: Some(task.description.clone()),
            agent: None,
            agent_id: None,
            started_at: task.started_at,
            dispatch: Some(Dispatch {
                position: task
                    .position
                    .or_else(|| self.call_position(&task.request_id, &task.call_id)),
                request_id: task.request_id.clone(),
                call_id: task.call_id.clone(),
                sequence: task.sequence,
            }),
            finished: None,
        });
        self.background
            .insert(target, (task.request_id.clone(), task.call_id.clone()));
        self.retain_tasks();
    }

    pub fn clear_inventory(&mut self, branch: &str) {
        self.questions.clear_branch(branch);
        self.tasks
            .retain(|task| task.branch_id != branch || task.finished.is_some());
        self.background
            .retain(|target, _| target.branch_id != branch);
        if self.owns(branch) {
            self.inputs.clear();
            for (_, index) in self.input_rows.drain() {
                Arc::make_mut(&mut self.rows[index]).pending = false;
            }
        }
    }

    pub fn pending_input(&mut self, input: &dim_agent_types::PendingInput) {
        if input.user.is_none() {
            return;
        }
        if input.applied
            && let Some(index) = self.rows.iter().position(|row| {
                row.cut == Some(input.sequence.saturating_sub(1))
                    && row.kind == RowKind::UserMessage
            })
        {
            self.row(index).pending = true;
            self.input_rows.insert(input.input_id.clone(), index);
        }
        self.inputs
            .retain(|existing| existing.input_id != input.input_id);
        self.inputs.push(input.clone());
    }

    pub fn prepend(&mut self, mut older: Self) {
        older.name_agents(self.agent_names.clone(), Vec::new());
        self.name_agents(older.agent_names.clone(), Vec::new());
        let older_turn_started = older.turn_started;
        self.turn_started |= older.turn_started;
        self.started.extend(older.started.iter().cloned());
        let mut continuing: HashMap<String, bool> = HashMap::new();
        for (row_id, (request, block)) in &self.text_rows {
            if *row_id != assistant_row_id(request, *block) {
                continue;
            }
            *continuing.entry(request.clone()).or_insert(false) |= *block == 0;
        }
        let open: Vec<(String, String)> = older
            .assistant_rows
            .iter()
            .map(|(request, index)| (request.clone(), older.rows[*index].row_id.clone()))
            .collect();
        let mut renames: HashMap<String, String> = HashMap::new();
        for (row_id, (request, block)) in &self.text_rows {
            if *row_id != assistant_row_id(request, *block) {
                continue;
            }
            let shift = older.text_closes.get(request).copied().unwrap_or(0);
            if shift == 0 {
                continue;
            }
            let new_id = assistant_row_id(request, block + shift);
            renames.insert(
                format!("scan-thought-{row_id}"),
                format!("scan-thought-{new_id}"),
            );
            renames.insert(row_id.clone(), new_id);
        }
        let mut provisionals: HashMap<String, String> = HashMap::new();
        let mut starts: Vec<(String, bool, bool)> = Vec::new();
        for (request, row_id) in &open {
            let Some((continuation, _)) =
                self.text_rows
                    .iter()
                    .find(|(_, (continued_request, block))| {
                        continued_request == request && *block == 0
                    })
            else {
                continue;
            };
            let shift = older.text_closes.get(request).copied().unwrap_or(0);
            let collides = if renames.contains_key(continuation.as_str()) {
                assistant_row_id(request, shift) == *row_id
            } else {
                *continuation == *row_id
            };
            if !collides {
                if *continuation != assistant_row_id(request, 0)
                    && *row_id != assistant_row_id(request, shift)
                    && !self.candidates.contains(continuation)
                    && !self.fragments.contains(continuation)
                {
                    continue;
                }
                renames.insert(
                    format!("scan-thought-{continuation}"),
                    format!("scan-thought-{row_id}"),
                );
                renames.insert(continuation.clone(), row_id.clone());
                provisionals.insert(row_id.clone(), continuation.clone());
                provisionals.insert(
                    format!("scan-thought-{row_id}"),
                    format!("scan-thought-{continuation}"),
                );
            }
            starts.push((
                row_id.clone(),
                older.candidates.contains(row_id),
                older.fragments.contains(row_id),
            ));
        }
        for row in self.rows.iter_mut() {
            let row = Arc::make_mut(row);
            if let Some(new_id) = renames.get(&row.row_id) {
                if let Some(provisional) = provisionals.get(new_id) {
                    row.provisional_id = Some(provisional.clone());
                }
                row.row_id = new_id.clone();
            }
        }
        for set in [&mut self.candidates, &mut self.fragments] {
            *set = std::mem::take(set)
                .into_iter()
                .map(|row_id| renames.get(&row_id).cloned().unwrap_or(row_id))
                .collect();
        }
        for (row_id, candidate, fragment) in starts {
            self.candidates.remove(&row_id);
            self.fragments.remove(&row_id);
            if fragment {
                self.fragments.insert(row_id);
            } else if candidate {
                self.candidates.insert(row_id);
            }
        }
        self.scan_rows = std::mem::take(&mut self.scan_rows)
            .into_iter()
            .map(|(row_id, state)| {
                let key = renames.get(&row_id).cloned().unwrap_or(row_id);
                (key, state)
            })
            .collect();
        self.text_rows = std::mem::take(&mut self.text_rows)
            .into_iter()
            .map(|(row_id, (request, block))| {
                let shift = older.text_closes.get(&request).copied().unwrap_or(0);
                let key = renames.get(&row_id).cloned().unwrap_or(row_id);
                (key, (request, block + shift))
            })
            .collect();
        let mut scan_merges: Vec<(String, String, bool)> = Vec::new();
        older.rows.retain(|row| {
            if let Some(existing) = self
                .rows
                .iter_mut()
                .find(|existing| existing.row_id == row.row_id)
            {
                if matches!(
                    row.kind,
                    RowKind::AssistantMessage | RowKind::StreamingAssistant
                ) {
                    let scan = older.scan_rows.get(&row.row_id);
                    scan_merges.push((
                        row.row_id.clone(),
                        scan.map(|state| state.raw.clone())
                            .unwrap_or_else(|| row.text.clone()),
                        existing.streaming,
                    ));
                } else if row.kind == RowKind::ToolCall && row.batch == existing.batch {
                    let existing = Arc::make_mut(existing);
                    existing.tool_lookup_done |= row.tool_lookup_done;
                    if existing.tool_input.is_none() {
                        existing.tool_name = row.tool_name.clone();
                        existing.tool_input = row.tool_input.clone();
                    }
                }
                false
            } else {
                true
            }
        });
        let merged: HashSet<String> = scan_merges
            .iter()
            .map(|(row_id, ..)| row_id.clone())
            .collect();
        let arrived: HashSet<String> = older.rows.iter().map(|row| row.row_id.clone()).collect();
        for row_id in &older.candidates {
            if arrived.contains(row_id) {
                self.candidates.insert(row_id.clone());
            }
        }
        for row_id in &older.fragments {
            if arrived.contains(row_id) {
                self.fragments.insert(row_id.clone());
            }
        }
        let proven: Vec<String> = self
            .candidates
            .iter()
            .chain(self.fragments.iter())
            .filter(|row_id| {
                let resident = !arrived.contains(*row_id) && !merged.contains(*row_id);
                self.text_rows
                    .get(*row_id)
                    .is_some_and(|(_, block)| *block > 0)
                    || resident
                        && (older_turn_started
                            || self
                                .text_rows
                                .get(*row_id)
                                .is_some_and(|(request, _)| older.started.contains(request)))
            })
            .cloned()
            .collect();
        let closes: Vec<String> = open
            .into_iter()
            .filter(|(request, row_id)| {
                !merged.contains(row_id)
                    && self.text_closes.get(request).copied().unwrap_or(0) > 0
                    && !continuing.get(request).copied().unwrap_or(false)
            })
            .map(|(_, row_id)| row_id)
            .collect();
        for (row_id, state) in older.scan_rows {
            if !merged.contains(&row_id) {
                self.scan_rows.entry(row_id).or_insert(state);
            }
        }
        for (row_id, entry) in older.text_rows {
            self.text_rows.entry(row_id).or_insert(entry);
        }
        let count = older.rows.len();
        for map in [&mut self.input_rows, &mut self.cards] {
            for index in map.values_mut() {
                *index += count;
            }
        }
        for index in self.tool_rows.values_mut() {
            *index += count;
        }
        for index in self.compaction_rows.values_mut() {
            *index += count;
        }
        for thought in self.thinking_rows.values_mut() {
            thought.index += count;
        }
        older.rows.append(&mut self.rows);
        self.rows = older.rows;
        for (row_id, older_raw, streaming) in scan_merges {
            let newer_raw = match self.scan_rows.remove(&row_id) {
                Some(state) => state.raw,
                None => self
                    .rows
                    .iter()
                    .find(|row| row.row_id == row_id)
                    .map(|row| row.text.clone())
                    .unwrap_or_default(),
            };
            let raw = format!("{older_raw}{newer_raw}");
            if self.fragments.contains(&row_id) {
                if let Some(index) = self.row_index(&row_id) {
                    let row = self.row(index);
                    row.streaming = streaming;
                    write_text(row, raw);
                }
                if let Some(at) = self.row_index(&format!("scan-thought-{row_id}")) {
                    self.remove_row(at);
                }
                continue;
            }
            let mut scanner = Scanner::default();
            scanner.advance(raw.as_bytes());
            let literal = scanner.split(!streaming).state == ScanState::Literal;
            self.scan_rows.insert(
                row_id.clone(),
                RowScan {
                    raw,
                    scanner,
                    shown_answer: 0,
                    shown_thought: 0,
                    excerpt: thinking::Excerpt::default(),
                },
            );
            self.apply_scan(&row_id, !streaming, true);
            if literal {
                self.scan_rows.remove(&row_id);
            }
        }
        for row_id in closes {
            if let Some(index) = self.row_index(&row_id) {
                self.row(index).streaming = false;
                self.row(index).kind = RowKind::AssistantMessage;
                self.settle_scan(&row_id);
            }
        }
        for row_id in proven {
            self.candidates.remove(&row_id);
            self.fragments.remove(&row_id);
            self.rescan(&row_id);
        }
        for (request, count) in older.text_closes {
            *self.text_closes.entry(request).or_default() += count;
        }
        self.assistant_rows.clear();
        for (index, row) in self.rows.iter().enumerate() {
            if row.kind != RowKind::StreamingAssistant {
                continue;
            }
            if let Some((request, _)) = self.text_rows.get(&row.row_id) {
                self.assistant_rows.insert(request.clone(), index);
            }
        }
    }

    pub fn trim(&mut self, limit: usize) {
        let count = self.rows.len().saturating_sub(limit);
        if count == 0 {
            return;
        }
        self.rows.drain(..count);
        for map in [
            &mut self.assistant_rows,
            &mut self.input_rows,
            &mut self.cards,
        ] {
            map.retain(|_, index| match index.checked_sub(count) {
                Some(at) => {
                    *index = at;
                    true
                }
                None => false,
            });
        }
        self.tool_rows
            .retain(|_, index| match index.checked_sub(count) {
                Some(at) => {
                    *index = at;
                    true
                }
                None => false,
            });
        self.compaction_rows
            .retain(|_, index| match index.checked_sub(count) {
                Some(at) => {
                    *index = at;
                    true
                }
                None => false,
            });
        self.thinking_rows
            .retain(|_, thought| match thought.index.checked_sub(count) {
                Some(at) => {
                    thought.index = at;
                    true
                }
                None => false,
            });
        let present: HashSet<&str> = self.rows.iter().map(|row| row.row_id.as_str()).collect();
        self.text_rows
            .retain(|row_id, _| present.contains(row_id.as_str()));
        self.scan_rows
            .retain(|row_id, _| present.contains(row_id.as_str()));
        self.candidates
            .retain(|row_id| present.contains(row_id.as_str()));
        self.fragments
            .retain(|row_id| present.contains(row_id.as_str()));
    }

    pub fn tasks(&self) -> &[TaskView] {
        &self.tasks
    }

    pub fn first_message(&self) -> Option<String> {
        self.rows
            .iter()
            .find(|row| row.kind == RowKind::UserMessage)
            .map(|row| row.text.clone())
    }

    pub fn missing_tool(&self) -> Option<(String, String)> {
        self.rows.iter().find_map(|row| {
            if row.kind != RowKind::ToolCall || row.tool_lookup_done {
                return None;
            }
            Some((row.batch.clone()?, row.call_id.clone()?))
        })
    }

    pub fn tool_lookup(
        &mut self,
        request: &str,
        call: &str,
        origin: Option<dim_agent_types::ToolUseView>,
    ) {
        if let Some(index) = self.rows.iter().position(|row| {
            row.batch.as_deref() == Some(request) && row.call_id.as_deref() == Some(call)
        }) {
            let row = self.row(index);
            row.tool_lookup_done = true;
            if let Some(origin) = origin {
                row.tool_name = Some(origin.call.name);
                row.tool_input = Some(Value::Object(origin.call.input));
            }
        }
    }

    pub fn tag_inherited(&mut self, branch: &str) {
        let prefix = format!("{branch}:");
        for row in &mut self.rows {
            let row = std::sync::Arc::make_mut(row);
            row.row_id = format!("{prefix}{}", row.row_id);
            row.provisional_id = row
                .provisional_id
                .as_ref()
                .map(|id| format!("{prefix}{id}"));
            row.parent_row = row.parent_row.as_ref().map(|id| format!("{prefix}{id}"));
            row.branch_id = Some(branch.to_owned());
            row.pending = false;
            row.streaming = false;
        }
    }

    pub fn rows(&self) -> &[Arc<ViewRow>] {
        &self.rows
    }

    pub fn directory(&mut self, entry: &dim_client::wire::BranchEntry) {
        if entry.branch_id == ROOT_BRANCH_ID {
            return;
        }
        let previous = self
            .lines
            .iter()
            .position(|line| line.id == entry.branch_id);
        let title = non_empty_title(entry.title.as_deref());
        let incoming_purpose = entry
            .purpose
            .as_deref()
            .map(first_line)
            .filter(|purpose| !purpose.is_empty());
        if previous.is_some()
            && title.is_none()
            && incoming_purpose.is_none()
            && entry.cut_messages.is_none()
            && entry.end.is_none()
        {
            return;
        }
        let prev = previous.map(|index| &self.lines[index]);
        let branch_point = entry
            .branch_point
            .or_else(|| prev.and_then(|line| line.branch_point));
        let state = if entry.state == "ended" {
            match &entry.end {
                Some(end) => match (&end.source, &end.ancestor) {
                    (_, Some(ancestor)) => LineState::EndedWith(ancestor.clone()),
                    (BranchSource::Tool { .. }, None) => LineState::EndedItself,
                    (BranchSource::Host { .. } | BranchSource::User { .. }, None) => {
                        LineState::EndedByOperation
                    }
                },
                None => match prev.map(|line| &line.state) {
                    Some(
                        state @ (LineState::EndedItself
                        | LineState::EndedByOperation
                        | LineState::EndedWith(_)),
                    ) => state.clone(),
                    _ => LineState::Ended,
                },
            }
        } else if let Some(state) = self.creation_failed.get(&entry.branch_id) {
            state.clone()
        } else {
            match prev.map(|line| &line.state) {
                Some(
                    state @ (LineState::Ended
                    | LineState::EndedItself
                    | LineState::EndedByOperation
                    | LineState::EndedWith(_)
                    | LineState::CreationFailed),
                ) => state.clone(),
                _ => LineState::Waiting,
            }
        };
        let view = LineView {
            id: entry.branch_id.clone(),
            parent: entry
                .parent_branch_id
                .clone()
                .or_else(|| prev.and_then(|line| line.parent.clone())),
            title: title.or_else(|| prev.and_then(|line| line.title.clone())),
            purpose: incoming_purpose
                .or_else(|| prev.map(|line| line.purpose.clone()))
                .unwrap_or_default(),
            state,
            running: prev.and_then(|line| line.running),
            branch_point,
            cut: match entry.cut_messages {
                Some(messages) => branch_point.map(|sequence| LineCut {
                    sequence,
                    messages: messages
                        .try_into()
                        .expect("message count fits the client address space"),
                }),
                None => prev.and_then(|line| line.cut),
            },
        };
        if let Some(index) = previous {
            self.lines[index] = view;
        } else {
            self.lines.push(view);
        }
    }

    pub fn line_views(&self) -> &[LineView] {
        &self.lines
    }

    pub fn creation_failed(&self, branch: &str) -> bool {
        self.creation_failed.contains_key(branch)
    }

    pub fn approvals(&self) -> Vec<ApprovalView> {
        self.approvals.clone()
    }

    pub fn questions(&self) -> Vec<crate::model::question::Call> {
        self.questions.calls().cloned().collect()
    }

    pub fn workflow(&self, run_id: &str) -> Option<&WorkflowView> {
        self.tasks.iter().find_map(|task| match &task.kind {
            TaskKind::Workflow(view) if task.id == run_id => Some(&**view),
            _ => None,
        })
    }

    fn workflow_mut(&mut self, run_id: &str) -> Option<&mut WorkflowView> {
        self.tasks.iter_mut().find_map(|task| match &mut task.kind {
            TaskKind::Workflow(view) if task.id == run_id => Some(&mut **view),
            _ => None,
        })
    }

    pub fn set_workflow(&mut self, branch_id: &str, status: WorkflowStatus) {
        self.adopt_workflow(branch_id, status.run, Some(status.activities));
    }

    pub fn apply_workflow_run(&mut self, branch_id: &str, run: WorkflowRun) {
        self.adopt_workflow(branch_id, run, None);
    }

    fn adopt_workflow(
        &mut self,
        branch_id: &str,
        run: WorkflowRun,
        activities: Option<WorkflowPage>,
    ) {
        let pending = self.workflow(&run.run_id).and_then(|view| view.pending);
        let unfinished = run.state.unfinished();
        let (activities, activities_truncated, activities_total) = match activities {
            Some(page) => (page.items, page.truncated, page.total),
            None => self
                .workflow(&run.run_id)
                .map_or((Vec::new(), false, 0), |view| {
                    (
                        view.activities.clone(),
                        view.activities_truncated,
                        view.activities_total,
                    )
                }),
        };
        let task = TaskView {
            id: run.run_id.clone(),
            branch_id: branch_id.to_owned(),
            label: run.name.clone(),
            command: None,
            agent: None,
            agent_id: None,
            started_at: run.created_at,
            dispatch: None,
            finished: run_finish(&run),
            kind: TaskKind::Workflow(Box::new(WorkflowView {
                run,
                activities,
                activities_truncated,
                activities_total,
                unavailable: false,
                pending: pending.filter(|_| unfinished),
            })),
        };
        match self
            .tasks
            .iter_mut()
            .find(|known| matches!(known.kind, TaskKind::Workflow(_)) && known.id == task.id)
        {
            Some(known) => *known = task,
            None => self.tasks.push(task),
        }
        self.retain_tasks();
    }

    pub fn workflow_event(&mut self, event: &WorkflowEvent) {
        let Some(view) = self.workflow_mut(&event.run_id) else {
            return;
        };
        match event.kind {
            WorkflowEventKind::RunChanged => {
                if let Some(state) = WorkflowState::from_name(&event.state) {
                    view.run.state = state;
                    view.run.event_sequence = view.run.event_sequence.max(event.sequence);
                    view.pending = None;
                }
            }
            WorkflowEventKind::ActivityChanged => {
                if let Some(state) = ActivityState::from_name(&event.state)
                    && let Some(activity) = view.activities.iter_mut().find(|activity| {
                        Some(activity.call_index) == event.call_index
                            && Some(activity.attempt) == event.attempt
                    })
                {
                    activity.state = state;
                }
            }
            WorkflowEventKind::ReportChanged => {
                if let Some(state) = ReportState::from_name(&event.state) {
                    view.run.report.state = state;
                }
            }
            WorkflowEventKind::ProgressLog | WorkflowEventKind::ProgressPhase => {}
        }
        self.retain_tasks();
    }

    pub fn workflow_unavailable(&mut self, run_id: &str) {
        if let Some(view) = self.workflow_mut(run_id) {
            view.unavailable = true;
        }
    }

    pub fn workflow_control_pending(&mut self, run_id: &str, action: Option<WorkflowAction>) {
        if let Some(view) = self.workflow_mut(run_id) {
            view.pending = action;
        }
    }

    fn adopt_position(&mut self, branch: &str, event_id: &str, position: Option<u32>) -> bool {
        let Some(task) = self
            .tasks
            .iter_mut()
            .find(|task| task.branch_id == branch && task.id == event_id)
        else {
            return false;
        };
        if let (Some(dispatch), Some(position)) = (&mut task.dispatch, position)
            && dispatch.position.is_none()
        {
            dispatch.position = Some(position);
            self.retain_tasks();
        }
        true
    }

    fn call_position(&self, request_id: &str, call_id: &str) -> Option<u32> {
        self.call_positions
            .get(&(request_id.to_owned(), call_id.to_owned()))
            .copied()
    }

    fn retain_tasks(&mut self) {
        let mut finished: Vec<_> = self
            .tasks
            .iter()
            .filter_map(|task| task.finished.as_ref().map(|finish| (finish.at, task)))
            .collect();
        if finished.len() > 50 {
            finished.sort_by(|(a_at, a), (b_at, b)| {
                b_at.cmp(a_at)
                    .then_with(|| a.branch_id.cmp(&b.branch_id))
                    .then_with(|| a.id.cmp(&b.id))
            });
            let kept: HashSet<(String, String)> = finished[..50]
                .iter()
                .map(|(_, task)| (task.branch_id.clone(), task.id.clone()))
                .collect();
            self.tasks.retain(|task| {
                task.finished.is_none() || kept.contains(&(task.branch_id.clone(), task.id.clone()))
            });
        }
        let mut first: HashMap<(String, String), u64> = HashMap::new();
        for task in &self.tasks {
            if let Some(dispatch) = &task.dispatch {
                let at = first
                    .entry((task.branch_id.clone(), dispatch.request_id.clone()))
                    .or_insert(task.started_at);
                *at = (*at).min(task.started_at);
            }
        }
        self.tasks.sort_by_cached_key(|task| match &task.dispatch {
            Some(dispatch) => (
                0,
                first[&(task.branch_id.clone(), dispatch.request_id.clone())],
                task.branch_id.clone(),
                dispatch.request_id.clone(),
                dispatch.position.unwrap_or(u32::MAX),
                dispatch.sequence,
                task.id.clone(),
            ),
            None => (
                1,
                task.started_at,
                task.branch_id.clone(),
                String::new(),
                0,
                0,
                task.id.clone(),
            ),
        });
    }

    fn card(&mut self, branch_id: &str, request_event_id: &str) -> Option<&mut MemberCard> {
        if branch_id != ROOT_BRANCH_ID {
            return None;
        }
        let index = *self.cards.get(request_event_id)?;
        self.row(index).member.as_deref_mut()
    }

    pub fn unfinished_members(&self) -> impl Iterator<Item = &str> {
        self.tasks
            .iter()
            .filter_map(|task| match (&task.kind, &task.finished) {
                (TaskKind::Member(MemberTarget::Session(id)), None) => Some(id.as_str()),
                _ => None,
            })
    }

    pub fn observe_member(
        &mut self,
        session_id: &str,
        model: Option<&str>,
        activity: Option<&str>,
        observation: &MemberConversationState,
    ) {
        let indexes: Vec<usize> = self.cards.values().copied().collect();
        for index in indexes {
            let Some(card) = &self.rows[index].member else {
                continue;
            };
            let observed = card.task.finished.is_none()
                && card.task.kind == TaskKind::Member(MemberTarget::Session(session_id.to_owned()));
            let model = model.map(str::to_owned).or_else(|| card.model.clone());
            if !observed
                || (card.model == model
                    && card.activity.as_deref() == activity
                    && card.observation.as_ref() == Some(observation))
            {
                continue;
            }
            let card = self.row(index).member.as_deref_mut().expect("card row");
            card.model = model;
            card.activity = activity.map(str::to_owned);
            card.observation = Some(observation.clone());
        }
    }

    pub fn name_agents(&mut self, names: HashMap<String, String>, asked: Vec<String>) {
        self.agents_read.extend(asked);
        self.agent_names.extend(names);
        let update = |task: &mut TaskView| {
            if let Some(name) = task
                .agent_id
                .as_ref()
                .and_then(|id| self.agent_names.get(id))
                && !name.is_empty()
            {
                task.agent = Some(name.clone());
            }
        };
        self.tasks.iter_mut().for_each(update);
        for row in self.rows.iter_mut().filter(|row| row.member.is_some()) {
            update(
                &mut Arc::make_mut(row)
                    .member
                    .as_deref_mut()
                    .expect("card row")
                    .task,
            );
        }
        self.refresh_result_labels();
    }

    fn refresh_result_labels(&mut self) {
        let owner = if self.owner.is_empty() {
            ROOT_BRANCH_ID
        } else {
            &self.owner
        };
        for task in self.tasks.iter().filter(|task| task.branch_id == owner) {
            let row_id = format!("agent-{}", task.id);
            if let Some(row) = self.rows.iter_mut().find(|row| row.row_id == row_id) {
                Arc::make_mut(row).display = Some(match &task.agent {
                    Some(agent) => format!("{} · {agent}", task.label),
                    None => task.label.clone(),
                });
            }
        }
    }

    pub fn unnamed_agents(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .tasks
            .iter()
            .chain(
                self.rows
                    .iter()
                    .filter_map(|row| row.member.as_ref().map(|card| &card.task)),
            )
            .filter_map(|task| task.agent_id.clone())
            .filter(|id| !self.agent_names.contains_key(id) && !self.agents_read.contains(id))
            .collect();
        ids.sort();
        ids.dedup();
        ids
    }

    pub fn activity(&self) -> Option<String> {
        let row = self.rows.iter().rev().find(|row| {
            matches!(
                row.kind,
                RowKind::ToolCall
                    | RowKind::Thinking
                    | RowKind::StreamingAssistant
                    | RowKind::AssistantMessage
            )
        })?;
        let line = match row.kind {
            RowKind::ToolCall => {
                let name = row.tool_name.as_deref().unwrap_or("tool");
                let detail = row
                    .tool_input
                    .as_ref()
                    .and_then(Value::as_object)
                    .and_then(|input| input.values().find_map(Value::as_str))
                    .and_then(|text| text.lines().next())
                    .unwrap_or("");
                format!("{name} {detail}")
            }
            RowKind::Thinking => "thinking".to_owned(),
            _ => row
                .text
                .lines()
                .rfind(|line| !line.trim().is_empty())?
                .to_owned(),
        };
        Some(line.trim().to_owned())
    }

    fn row(&mut self, index: usize) -> &mut ViewRow {
        Arc::make_mut(&mut self.rows[index])
    }

    fn blank_row(row_id: String, kind: RowKind, text: String) -> ViewRow {
        ViewRow {
            row_id,
            branch_id: None,
            provisional_id: None,
            kind,
            text,
            text_revision: 0,
            display: None,
            streaming: false,
            replaceable: false,
            elapsed_ms: None,
            tone: None,
            call_id: None,
            tool_lookup_done: false,
            tool_name: None,
            tool_input: None,
            batch: None,
            parent_call_id: None,
            pending: false,
            parked: false,
            result_text: None,
            result_is_error: false,
            diff: None,
            exit_code: None,
            member: None,
            cut: None,
            line: None,
            parent_row: None,
            compaction: None,
            failure: None,
            reportable: false,
            review: None,
        }
    }

    fn push(&mut self, row_id: String, kind: RowKind, text: String) -> usize {
        self.rows
            .push(Arc::new(Self::blank_row(row_id, kind, text)));
        self.rows.len() - 1
    }

    fn insert_row(&mut self, index: usize, row: ViewRow) -> usize {
        self.rows.insert(index, Arc::new(row));
        for value in self.assistant_rows.values_mut() {
            if *value >= index {
                *value += 1;
            }
        }
        for thought in self.thinking_rows.values_mut() {
            if thought.index >= index {
                thought.index += 1;
            }
        }
        for value in self.tool_rows.values_mut() {
            if *value >= index {
                *value += 1;
            }
        }
        for value in self.compaction_rows.values_mut() {
            if *value >= index {
                *value += 1;
            }
        }
        for value in self.input_rows.values_mut() {
            if *value >= index {
                *value += 1;
            }
        }
        for value in self.cards.values_mut() {
            if *value >= index {
                *value += 1;
            }
        }
        index
    }

    fn apply_scan(&mut self, row_id: &str, complete: bool, rewrite: bool) {
        if self.row_index(row_id).is_none() {
            return;
        }
        let Some((split, answer_piece, thought_piece, thought_len)) =
            self.scan_rows.get_mut(row_id).map(|state| {
                let split = state.scanner.split(complete);
                let answer = scan_piece(&state.raw, split.answer, &mut state.shown_answer, rewrite);
                let thought =
                    scan_piece(&state.raw, split.thought, &mut state.shown_thought, rewrite);
                match &thought {
                    ScanPiece::Skip => {}
                    ScanPiece::Append(text) => state.excerpt.push(text),
                    ScanPiece::Replace(text) => {
                        state.excerpt = thinking::Excerpt::default();
                        state.excerpt.push(text);
                    }
                }
                (split, answer, thought, split.thought.1 - split.thought.0)
            })
        else {
            return;
        };
        let excerpt = self
            .scan_rows
            .get(row_id)
            .map(|state| state.excerpt.text())
            .unwrap_or_default();
        let index = self.row_index(row_id).expect("the answer row remains");
        let settled = split.state != ScanState::Undecided && split.state != ScanState::Open;
        let thought_id = format!("scan-thought-{row_id}");
        let mut thought_index = self.row_index(&thought_id);
        if thought_len == 0 {
            if let Some(at) = thought_index {
                self.remove_row(at);
                thought_index = None;
            }
        } else if thought_index.is_none() {
            let mut thought = Self::blank_row(thought_id, RowKind::Thinking, String::new());
            thought.streaming = !settled;
            thought_index = Some(self.insert_row(index, thought));
        }
        if let Some(at) = thought_index {
            let row = self.row(at);
            write_piece(row, thought_piece);
            row.streaming = !settled;
            row.replaceable = !settled;
            row.display = Some(excerpt);
        }
        let index = self.row_index(row_id).expect("the answer row remains");
        let row = self.row(index);
        write_piece(row, answer_piece);
    }

    fn ungroup(&mut self, row_id: &str) {
        let Some(state) = self.scan_rows.get_mut(row_id) else {
            return;
        };
        state.scanner.flush();
        self.apply_scan(row_id, false, true);
        self.scan_rows.remove(row_id);
    }

    fn rescan(&mut self, row_id: &str) {
        let Some(index) = self.row_index(row_id) else {
            return;
        };
        let raw = self
            .scan_rows
            .get(row_id)
            .map(|state| state.raw.clone())
            .unwrap_or_else(|| self.rows[index].text.clone());
        let mut scanner = Scanner::default();
        scanner.advance(raw.as_bytes());
        if scanner.split(false).state == ScanState::Literal {
            return;
        }
        let streaming = self.rows[index].streaming;
        self.scan_rows.insert(
            row_id.to_owned(),
            RowScan {
                raw,
                scanner,
                shown_answer: 0,
                shown_thought: 0,
                excerpt: thinking::Excerpt::default(),
            },
        );
        if streaming {
            self.apply_scan(row_id, false, true);
        } else {
            self.settle_scan(row_id);
        }
    }

    fn settle_scan(&mut self, row_id: &str) {
        let keep = self
            .scan_rows
            .get_mut(row_id)
            .map(|state| state.scanner.split(true).state != ScanState::Literal);
        let Some(keep) = keep else {
            return;
        };
        self.apply_scan(row_id, true, true);
        if !keep {
            self.scan_rows.remove(row_id);
        }
    }

    fn row_index(&self, row_id: &str) -> Option<usize> {
        self.rows.iter().position(|row| row.row_id == row_id)
    }

    pub fn mark_reportable_error(&mut self, previous_rows: usize) -> bool {
        if previous_rows >= self.rows.len() {
            return false;
        }
        let Some(row) = self
            .rows
            .last_mut()
            .filter(|row| row.kind == RowKind::Error)
        else {
            return false;
        };
        Arc::make_mut(row).reportable = true;
        true
    }

    fn push_error(&mut self, text: String, failure: Option<FailureDetail>) {
        let index = self.push(format!("error-{}", self.rows.len()), RowKind::Error, text);
        let row = self.row(index);
        row.tone = Some(RowTone::Danger);
        row.failure = failure;
    }

    pub fn progress(&mut self, progress: &Progress) {
        self.retry = progress.retry.as_ref().map(|retry| RetryView {
            attempt: retry.attempt,
            max_attempts: retry.max_attempts,
            retry_at_ms: retry.retry_at_ms,
            kind: retry.kind,
            reason: retry.reason.clone(),
        });
        let Some(request_id) = &progress.request_id else {
            return;
        };
        let has_delta =
            progress.thinking_delta.is_some() && progress.thinking_base_length.is_some();
        let thinking_non_empty = !progress.thinking.is_empty()
            || progress
                .thinking_delta
                .as_deref()
                .is_some_and(|delta| !delta.is_empty());
        if self.thinking_rows.get(request_id).is_some_and(|thought| {
            thought.written.is_empty()
                && (progress.thinking.is_empty() && !has_delta && progress.thinking_offset == 0
                    || progress.thinking_part_id.is_some()
                        && progress.thinking_part_id != thought.part_id)
        }) {
            self.discard_thinking(request_id);
            if self.showed_thinking.remove(request_id) {
                self.showed.remove(request_id);
            }
        }
        if thinking_non_empty && self.showed.insert(request_id.clone()) {
            self.showed_thinking.insert(request_id.clone());
        }
        if !progress.text.is_empty() {
            self.showed.insert(request_id.clone());
            self.showed_thinking.remove(request_id);
        }
        if !thinking_non_empty {
            return;
        }
        let committed_chars = self
            .thinking_characters
            .get(request_id)
            .copied()
            .unwrap_or(0);
        if committed_chars != progress.thinking_offset {
            return;
        }
        if let Some(base_len) = progress.thinking_base_length
            && progress.thinking_delta.is_some()
        {
            let existing_chars = self
                .thinking_rows
                .get(request_id)
                .map_or(0, |thought| thought.live_chars);
            let current_end = progress.thinking_offset.saturating_add(existing_chars);
            if base_len < progress.thinking_offset || base_len > current_end {
                return;
            }
        }
        let index = self.open_thinking(request_id);
        let thought = self
            .thinking_rows
            .get_mut(request_id)
            .expect("opened above");
        if progress.thinking_part_id.is_some() {
            thought.part_id = progress.thinking_part_id.clone();
        }
        if let Some(started_at) = progress.thinking_started_at {
            thought.started_at.get_or_insert(started_at);
        }
        match (
            progress.thinking_delta.as_deref(),
            progress.thinking_base_length,
        ) {
            (Some(delta), Some(base_len)) => {
                let current_end = progress.thinking_offset.saturating_add(thought.live_chars);
                if base_len == current_end {
                    thought.live.push_str(delta);
                    thought.live_chars += delta.chars().count() as u64;
                } else {
                    let keep_chars = (base_len - progress.thinking_offset) as usize;
                    let cut = thought
                        .live
                        .char_indices()
                        .nth(keep_chars)
                        .map_or(thought.live.len(), |(idx, _)| idx);
                    thought.live.truncate(cut);
                    thought.live.push_str(delta);
                    thought.live_chars = (keep_chars as u64) + delta.chars().count() as u64;
                }
            }
            _ => {
                thought.live.clone_from(&progress.thinking);
                thought.live_chars = progress.thinking.chars().count() as u64;
            }
        }
        let text = format!("{}{}", thought.written, thought.live);
        let mut excerpt = thought.excerpt.clone();
        excerpt.push(&thought.live);
        let row = self.row(index);
        write_text(row, text);
        row.display = Some(excerpt.text());
    }

    fn open_thinking(&mut self, request_id: &str) -> usize {
        if let Some(thought) = self.thinking_rows.get(request_id) {
            return thought.index;
        }
        let index = self.push(
            format!("thinking-{request_id}-{}", self.thinking_seq),
            RowKind::Thinking,
            String::new(),
        );
        self.thinking_seq += 1;
        self.row(index).streaming = true;
        self.thinking_rows.insert(
            request_id.to_owned(),
            OpenThought {
                index,
                written: String::new(),
                live: String::new(),
                live_chars: 0,
                excerpt: thinking::Excerpt::default(),
                started_at: None,
                part_id: None,
            },
        );
        index
    }

    fn empty_thought(&self, request_id: &str) -> bool {
        self.thinking_rows
            .get(request_id)
            .is_some_and(|thought| thought.written.is_empty())
    }

    fn replaced_thought(&self, request_id: &str, event_id: &str) -> bool {
        !event_id.is_empty()
            && self.thinking_rows.get(request_id).is_some_and(|thought| {
                thought.written.is_empty()
                    && thought
                        .part_id
                        .as_deref()
                        .is_some_and(|part_id| !part_id.is_empty() && part_id != event_id)
            })
    }

    fn discard_thinking(&mut self, request_id: &str) {
        let Some(thought) = self.thinking_rows.remove(request_id) else {
            return;
        };
        self.remove_row(thought.index);
    }

    fn remove_row(&mut self, index: usize) {
        self.rows.remove(index);
        let shift = |value: &mut usize| {
            debug_assert_ne!(
                *value, index,
                "removed row {index} still referenced by projection index map"
            );
            if *value > index {
                *value -= 1;
            }
        };
        for value in self.assistant_rows.values_mut() {
            shift(value);
        }
        for thought in self.thinking_rows.values_mut() {
            shift(&mut thought.index);
        }
        for value in self.tool_rows.values_mut() {
            shift(value);
        }
        for value in self.compaction_rows.values_mut() {
            shift(value);
        }
        for value in self.input_rows.values_mut() {
            shift(value);
        }
        for value in self.cards.values_mut() {
            shift(value);
        }
    }

    fn close_thinking(&mut self, request_id: &str, closed_at: u64) {
        if let Some(mut thought) = self.thinking_rows.remove(request_id) {
            thought.excerpt.finish();
            let row = self.row(thought.index);
            row.streaming = false;
            write_text(row, thought.written);
            row.display = Some(thought.excerpt.text());
            row.elapsed_ms = thought
                .started_at
                .map(|start| closed_at.saturating_sub(start));
        }
    }

    fn close_assistant(&mut self, request_id: &str) {
        *self.text_closes.entry(request_id.to_owned()).or_default() += 1;
        if let Some(index) = self.assistant_rows.remove(request_id) {
            self.row(index).streaming = false;
            self.row(index).kind = RowKind::AssistantMessage;
            let row_id = self.rows[index].row_id.clone();
            self.settle_scan(&row_id);
        }
    }

    fn finish_compaction(&mut self, sequence: u64, start: Option<u64>, view: CompactionView) {
        let index = match start.and_then(|start| self.compaction_rows.remove(&start)) {
            Some(index) => index,
            None => self.push(
                format!("compaction-{sequence}"),
                RowKind::Compaction,
                String::new(),
            ),
        };
        self.row(index).compaction = Some(view);
    }

    pub fn compaction_detail(
        &mut self,
        event_id: &str,
        sequence: u64,
        state: CompactionDetailState,
        data: Option<&dim_agent_types::ContextCompactionData>,
    ) -> bool {
        let Some(index) = self.rows.iter().position(|row| {
            row.compaction
                .as_ref()
                .and_then(|view| view.detail.as_ref())
                .is_some_and(|detail| detail.event_id == event_id && detail.sequence == sequence)
        }) else {
            return false;
        };
        let view = self.row(index).compaction.as_mut().expect("compaction row");
        if let Some(data) = data {
            let loaded = compaction_view(&data.outcome);
            view.text = loaded.text;
        } else {
            view.text = "".into();
        }
        view.detail.as_mut().expect("detail identity").state = state;
        true
    }

    fn complete_tool(
        &mut self,
        request_id: &str,
        call_id: &str,
        result: &ToolResult,
        create_if_missing: bool,
    ) {
        let index = self
            .tool_rows
            .remove(&(request_id.to_owned(), call_id.to_owned()))
            .or_else(|| {
                self.rows.iter().position(|row| {
                    row.call_id.as_deref() == Some(call_id)
                        && row.batch.as_deref() == Some(request_id)
                })
            })
            .or_else(|| {
                if !create_if_missing {
                    return None;
                }
                let row_id =
                    serde_json::to_string(&(request_id, call_id)).expect("tool identity is JSON");
                let index = self.push(row_id, RowKind::ToolCall, String::new());
                let row = self.row(index);
                row.call_id = Some(call_id.into());
                row.batch = Some(request_id.into());
                Some(index)
            });
        let Some(index) = index else {
            return;
        };
        let row = self.row(index);
        row.pending = false;
        row.parked = false;
        row.result_is_error = result.is_error == Some(true);
        row.result_text = Some(result_text(result));
        let structured = |key: &str| result.structured_content.as_ref()?.get(key);
        row.diff = structured("diff")
            .and_then(Value::as_str)
            .map(str::to_owned);
        row.exit_code = structured("exitCode").and_then(Value::as_i64);
    }
}

fn compaction_view(outcome: &ContextCompactionResult) -> CompactionView {
    let mut missing_sections = Vec::new();
    let (state, text, insufficient) = match outcome {
        ContextCompactionResult::Completed {
            strategy,
            replacement,
            diagnostics,
            replacement_parts,
            ..
        } => {
            let text = replacement_text(replacement, *replacement_parts);
            missing_sections = diagnostics.strategy.missing_sections();
            let insufficient = compaction_sizes(diagnostics.insufficient_space.as_ref());
            (CompactionState::completed(strategy), text, insufficient)
        }
        ContextCompactionResult::Skipped { reason, .. } => {
            (CompactionState::Skipped, reason.clone(), Vec::new())
        }
        ContextCompactionResult::Failed { error, .. } => {
            (CompactionState::Failed, error.clone(), Vec::new())
        }
        ContextCompactionResult::Cancelled { reason } => {
            (CompactionState::Cancelled, reason.clone(), Vec::new())
        }
    };
    CompactionView {
        detail: None,
        state,
        text: text.into(),
        missing_sections,
        insufficient,
    }
}

enum ScanPiece {
    Skip,
    Append(String),
    Replace(String),
}

fn scan_piece(raw: &str, range: (usize, usize), shown: &mut usize, rewrite: bool) -> ScanPiece {
    debug_assert!(range.0 <= range.1 && range.1 <= raw.len());
    let len = range.1 - range.0;
    if rewrite {
        *shown = len;
        return ScanPiece::Replace(raw[range.0..range.1].to_string());
    }
    debug_assert!(
        len >= *shown,
        "incremental scan_piece shrank from {} to {len} without rewrite",
        *shown
    );
    let pending = len.saturating_sub(*shown);
    *shown = len;
    if pending == 0 {
        return ScanPiece::Skip;
    }
    ScanPiece::Append(raw[range.1 - pending..range.1].to_string())
}

fn write_text(row: &mut ViewRow, text: String) {
    if !text.starts_with(&row.text) {
        row.text_revision += 1;
    }
    row.text = text;
}

fn write_piece(row: &mut ViewRow, piece: ScanPiece) {
    match piece {
        ScanPiece::Skip => {}
        ScanPiece::Append(text) => row.text.push_str(&text),
        ScanPiece::Replace(text) => write_text(row, text),
    }
}

fn assistant_row_id(request: &str, block: u64) -> String {
    if block == 0 {
        format!("assistant-{request}")
    } else {
        format!("assistant-{request}-{block}")
    }
}

fn compaction_sizes(space: Option<&dim_agent_types::InsufficientSpace>) -> Vec<CompactionPartSize> {
    space
        .into_iter()
        .flat_map(|space| &space.parts)
        .map(|part| CompactionPartSize {
            part: compaction_part(part.part),
            tokens: part.tokens,
        })
        .collect()
}

fn compaction_part(part: InsufficientSpacePartName) -> CompactionPart {
    match part {
        InsufficientSpacePartName::SystemPrompt => CompactionPart::SystemPrompt,
        InsufficientSpacePartName::Tools => CompactionPart::Tools,
        InsufficientSpacePartName::AppendedMessages => CompactionPart::AppendedMessages,
        InsufficientSpacePartName::KeyedBaseline => CompactionPart::KeyedBaseline,
        InsufficientSpacePartName::PinnedInputs => CompactionPart::PinnedInputs,
        InsufficientSpacePartName::Digest => CompactionPart::Digest,
        InsufficientSpacePartName::Summary => CompactionPart::Summary,
    }
}

fn replacement_text(replacement: &[Message], parts: Option<ReplacementParts>) -> String {
    let length = replacement.len();
    let strategy = parts.map_or(length, |parts| {
        usize::try_from(parts.strategy)
            .unwrap_or(usize::MAX)
            .min(length)
    });
    messages_text(&replacement[..strategy])
}

fn messages_text(messages: &[Message]) -> String {
    let mut texts: Vec<&str> = Vec::new();
    for message in messages {
        match &message.content {
            MessageContent::Text(text) => texts.push(text),
            MessageContent::Parts(parts) => texts.extend(parts.iter().filter_map(|part| {
                let MessagePart::Text { text, .. } = part else {
                    return None;
                };
                Some(text.as_str())
            })),
        }
    }
    texts.join("\n")
}

pub(crate) fn result_text(result: &ToolResult) -> String {
    match &result.content {
        ToolContent::Text(text) => text.clone(),
        ToolContent::Blocks(blocks) => text_of(blocks),
    }
}

fn hook_follow_up(text: &str) -> Option<String> {
    if markup::element(text)? != "dim-hooks" {
        return None;
    }
    let open = text.strip_prefix("<dim-hooks")?;
    let attributes = open.split_once('>')?.0;
    (attr(attributes, "kind")? == "follow-up")
        .then(|| unescape(&element_body(text, "</dim-hooks>")))
}

fn branch_notice(text: &str, mode: Option<InputMode>) -> Option<String> {
    if let Some(rest) = text.strip_prefix("<dim-branch-message") {
        let from = attr(rest, "from")?;
        let steer = match mode {
            Some(InputMode::Steer) => " (steer)",
            _ => "",
        };
        let ending = match attr(rest, "final") {
            Some(_) => ", final",
            None => "",
        };
        let body = unescape(&one_line(&element_body(text, "</dim-branch-message>")));
        return Some(format!("◂ from {from}{steer}{ending}  {body}"));
    }
    if let Some(rest) = text.strip_prefix("<dim-branch-idle") {
        let branch = attr(rest, "branch")?;
        let status = attr(rest, "status").unwrap_or("idle");
        return Some(format!("◂ {branch} is waiting ({status})"));
    }
    let rest = text.strip_prefix("<dim-branch-ended")?;
    let branch = attr(rest, "branch")?;
    Some(format!("◂ {branch} ended"))
}

fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn attr<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!("{name}=\"");
    let start = text.find(&needle)? + needle.len();
    let end = text[start..].find('"')? + start;
    Some(&text[start..end])
}

fn element_body(text: &str, close: &str) -> String {
    let body = text.split_once('\n').map_or("", |(_, body)| body);
    body.trim_suffix(close).trim().to_owned()
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}
const SKILL_BLOCK: &str = "<dim-skill name=\"";

fn text_of(blocks: &[dim_agent_types::ToolContentBlock]) -> String {
    blocks
        .iter()
        .filter_map(dim_agent_types::ToolContentBlock::text)
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn user_text(blocks: &[ContentBlock]) -> String {
    blocks
        .iter()
        .enumerate()
        .filter(|(index, block)| match block {
            ContentBlock::Text { text } => !markup::runtime_context(*index, text),
            _ => true,
        })
        .filter_map(|(_, block)| block.text())
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn hook_contexts(blocks: &[ContentBlock]) -> Vec<String> {
    blocks
        .iter()
        .enumerate()
        .filter_map(|(index, block)| {
            let ContentBlock::Text { text } = block else {
                return None;
            };
            (markup::runtime_element(index, text) == Some("dim-hooks"))
                .then(|| unescape(&element_body(text, "</dim-hooks>")))
        })
        .collect()
}

pub(crate) fn raw_input_line(blocks: &[dim_agent_types::InputBlock]) -> Option<String> {
    blocks.iter().find_map(|block| {
        let dim_agent_types::InputBlock::Raw { text, .. } = block;
        let body = hook_follow_up(text)?;
        Some(hook_follow_up_label(body.trim().lines().count().max(1)))
    })
}

pub(crate) fn skill_loaded_label(name: &str) -> String {
    crate::ui::i18n::tf("Skill loaded: {name}", &[("name", name)])
}

pub(crate) fn context_lines(blocks: &[ContentBlock]) -> Vec<String> {
    blocks
        .iter()
        .enumerate()
        .filter_map(|(index, block)| match block {
            ContentBlock::Text { text } => {
                if let Some(name) = loaded_skill(index, block) {
                    Some(skill_loaded_label(&name))
                } else if markup::runtime_element(index, text) == Some("dim-hooks") {
                    let body = element_body(text, "</dim-hooks>");
                    Some(hook_context_label(body.trim().lines().count().max(1)))
                } else {
                    None
                }
            }
            _ => None,
        })
        .collect()
}

pub(crate) fn hook_context_label(lines: usize) -> String {
    match lines {
        1 => crate::ui::i18n::tf("Hook context · {count} line", &[("count", "1")]),
        count => crate::ui::i18n::tf(
            "Hook context · {count} lines",
            &[("count", &count.to_string())],
        ),
    }
}

pub(crate) fn hook_follow_up_label(lines: usize) -> String {
    match lines {
        1 => crate::ui::i18n::tf("Stop hook follow-up · {count} line", &[("count", "1")]),
        count => crate::ui::i18n::tf(
            "Stop hook follow-up · {count} lines",
            &[("count", &count.to_string())],
        ),
    }
}

fn recallable(blocks: &[ContentBlock]) -> bool {
    blocks.iter().enumerate().all(|(index, block)| match block {
        ContentBlock::Text { text } => index == 0 || markup::runtime_context(index, text),
        _ => false,
    })
}

fn loaded_skill(index: usize, block: &ContentBlock) -> Option<String> {
    let ContentBlock::Text { text } = block else {
        return None;
    };
    if markup::runtime_element(index, text) != Some("dim-skill") {
        return None;
    }
    let rest = text.strip_prefix(SKILL_BLOCK)?;
    let name = rest.split('"').next()?;
    (!name.is_empty()).then(|| {
        name.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&amp;", "&")
    })
}

fn user_display(blocks: &[ContentBlock]) -> Option<String> {
    blocks
        .iter()
        .any(|block| matches!(block, ContentBlock::Image { .. }))
        .then(|| user_lines(blocks, |text, _| text.to_owned()))
}

pub(crate) fn user_lines(
    blocks: &[ContentBlock],
    attachment: impl Fn(&str, &str) -> String,
) -> String {
    let mut images = 0;
    let mut lines = Vec::new();
    for (index, block) in blocks.iter().enumerate() {
        match block {
            ContentBlock::Text { text } if markup::runtime_context(index, text) => {}
            ContentBlock::Text { text } => lines.push(text.clone()),
            ContentBlock::Attachment { text, name, .. } => lines.push(attachment(text, name)),
            ContentBlock::Image { .. } => {
                images += 1;
                lines.push(crate::media::images::marker(images, ""));
            }
        }
    }
    lines.join("\n")
}

fn presentation_line(presentation: &dim_agent_types::ProviderPresentation, error: &str) -> String {
    let message = presentation.server_message.as_deref().unwrap_or(error);
    let action = presentation
        .action
        .as_deref()
        .map(|action| format!(". {action}"))
        .unwrap_or_default();
    format!("model failed: {message}{action}")
}

pub(crate) fn failure_phrase(kind: ModelFailureKind, reason: Option<&str>) -> String {
    let reason = reason
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
        .map(|reason| reason.trim_suffix('.'));
    let meaning = crate::ui::i18n::t(kind.meaning());
    match reason {
        Some(reason) => format!("{meaning}: {reason}"),
        None => meaning.to_owned(),
    }
}

pub(crate) fn failure_line(failure: &ModelFailure, incomplete: bool) -> String {
    let prefix = if incomplete {
        format!(
            "{} ",
            crate::ui::i18n::t("The response above is incomplete.")
        )
    } else {
        String::new()
    };
    let attempts = if failure.attempts > 1 {
        let seconds = failure.waited_ms.saturating_add(500) / 1000;
        format!(
            " {}",
            crate::ui::i18n::tf(
                "Tried {count} times over {seconds} s.",
                &[
                    ("count", &failure.attempts.to_string()),
                    ("seconds", &seconds.to_string()),
                ]
            )
        )
    } else {
        String::new()
    };
    if failure.kind == ModelFailureKind::OutputLimit
        && failure.provider_code.as_deref() == Some("model_context_window_exceeded")
    {
        return format!(
            "{prefix}{} {}{attempts}",
            crate::ui::i18n::t("The context window is full."),
            crate::ui::i18n::t(ModelFailureKind::ContextTooLong.action())
        );
    }
    format!(
        "{prefix}{}. {}{attempts}",
        failure_phrase(failure.kind, failure.reason.as_deref()),
        crate::ui::i18n::t(failure.kind.action())
    )
}

pub(crate) fn retry_seconds(retry_at_ms: u64) -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64);
    retry_at_ms.saturating_sub(now).div_ceil(1000)
}

fn run_finish(run: &crate::wire::WorkflowRun) -> Option<TaskFinish> {
    let (status, outcome) = match run.state {
        WorkflowState::Completed => ("Completed", TaskOutcome::Completed),
        WorkflowState::Failed => ("Failed", TaskOutcome::Failed),
        WorkflowState::Stopped => ("Stopped", TaskOutcome::Stopped),
        WorkflowState::Running | WorkflowState::Paused | WorkflowState::Stopping => return None,
    };
    Some(TaskFinish {
        at: run.ended_at.unwrap_or(run.updated_at),
        status,
        outcome,
        replayed: true,
        text: String::new(),
        exit_code: None,
    })
}

fn failure_detail(failure: &ModelFailure, plan_recovery: Option<PlanRecovery>) -> FailureDetail {
    FailureDetail {
        plan_recovery,
        kind: failure.kind,
        status: failure.status,
        provider_code: failure.provider_code.clone(),
        request_id: failure.request_id.clone(),
        attempts: failure.attempts,
        waited_ms: failure.waited_ms,
        retry_after_ms: failure.retry_after_ms,
        cause: failure.cause.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(projection: &mut Projection, events: &[serde_json::Value]) {
        for event in events {
            let event: Event = serde_json::from_value(event.clone()).unwrap();
            projection.apply("main", &event);
        }
    }

    fn step(sequence: u64, name: &str, delta: &str) -> serde_json::Value {
        serde_json::json!({
            "sequence": sequence,
            "create_at": sequence * 1000,
            "type": "step",
            "name": name,
            "data": { "turn_id": "t1", "request_id": "r1", "delta": delta },
        })
    }

    fn step_with_id(sequence: u64, id: &str, name: &str, delta: &str) -> serde_json::Value {
        let mut step = step(sequence, name, delta);
        step["id"] = id.into();
        step
    }

    fn diagnostics() -> serde_json::Value {
        serde_json::json!({
            "reason": "auto",
            "trigger": "threshold",
            "estimatedInputTokens": 300.0,
            "entriesReplaced": 3,
            "modelCallCount": 1,
            "durationMs": 10,
            "strategy": {"kind": "summary"},
        })
    }

    fn compaction_start(sequence: u64) -> serde_json::Value {
        serde_json::json!({
            "sequence": sequence,
            "create_at": sequence * 1000,
            "type": "context",
            "name": "compaction-start",
            "data": {"through": 2, "trigger": "threshold", "strategy": "summary"},
        })
    }

    fn compaction(
        sequence: u64,
        start: Option<u64>,
        outcome: serde_json::Value,
    ) -> serde_json::Value {
        let mut data = serde_json::json!({"through": 2});
        if let Some(start) = start {
            data["start"] = serde_json::json!(start);
        }
        let serde_json::Value::Object(outcome) = outcome else {
            panic!("an outcome is an object")
        };
        for (key, value) in outcome {
            data[key] = value;
        }
        serde_json::json!({
            "sequence": sequence,
            "create_at": sequence * 1000,
            "type": "context",
            "name": "compaction",
            "data": data,
        })
    }

    fn model_start(sequence: u64) -> serde_json::Value {
        serde_json::json!({
            "sequence": sequence,
            "create_at": sequence * 1000,
            "type": "step",
            "name": "model-start",
            "data": { "turn_id": "t1", "request_id": "r1" },
        })
    }

    fn model_start_req(sequence: u64, request: &str) -> serde_json::Value {
        serde_json::json!({
            "sequence": sequence,
            "create_at": sequence * 1000,
            "type": "step",
            "name": "model-start",
            "data": { "turn_id": "t1", "request_id": request },
        })
    }

    fn progress(thinking: &str, offset: u64) -> Progress {
        serde_json::from_value(serde_json::json!({
            "sessionId": "s", "branchId": "main", "requestId": "r1",
            "text": "", "textOffset": 0,
            "thinking": thinking, "thinkingOffset": offset,
        }))
        .unwrap()
    }

    fn part_progress(thinking: &str, part_id: &str, started_at: u64) -> Progress {
        serde_json::from_value(serde_json::json!({
            "sessionId": "s", "branchId": "main", "requestId": "r1",
            "text": "", "textOffset": 0,
            "thinking": thinking, "thinkingOffset": 0,
            "thinkingPartId": part_id,
            "thinkingStartedAt": started_at,
        }))
        .unwrap()
    }

    fn empty_progress() -> Progress {
        serde_json::from_value(serde_json::json!({
            "sessionId": "s", "branchId": "main", "requestId": "r1",
            "text": "", "textOffset": 0, "thinking": "", "thinkingOffset": 0,
        }))
        .unwrap()
    }

    fn delta_progress(
        delta: &str,
        base_length: u64,
        offset: u64,
        part_id: &str,
        started_at: u64,
    ) -> Progress {
        serde_json::from_value(serde_json::json!({
            "sessionId": "s", "branchId": "main", "requestId": "r1",
            "text": "", "textOffset": 0,
            "thinking": "", "thinkingOffset": offset,
            "thinkingDelta": delta, "thinkingBaseLength": base_length,
            "thinkingPartId": part_id,
            "thinkingStartedAt": started_at,
        }))
        .unwrap()
    }

    #[test]
    fn reasoning_reconstructs_incremental_thinking_deltas_and_recovers_on_snapshot() {
        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[
                serde_json::json!({
                    "id": "in-1", "sequence": 1, "create_at": 1000,
                    "type": "input", "name": "message", "data": {}
                }),
                model_start(2),
            ],
        );
        projection.progress(&part_progress("思考🚀：", "p1", 1000));
        projection.progress(&delta_progress("第一步", 4, 0, "p1", 1000));
        projection.progress(&delta_progress("", 7, 0, "p1", 1000));
        projection.progress(&delta_progress("、第二步", 7, 0, "p1", 1000));
        let rows = projection.snapshot().rows;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].text, "思考🚀：第一步、第二步");
        assert!(rows[0].streaming);

        projection.progress(&part_progress("第二段", "p2", 2000));
        let rows = projection.snapshot().rows;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].text, "第二段");

        projection.progress(&empty_progress());
        assert!(projection.snapshot().rows.is_empty());
    }

    #[test]
    fn reasoning_streams_from_progress_and_settles_as_written() {
        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[
                serde_json::json!({ "id": "in-1", "sequence": 1, "create_at": 1000, "type": "input", "name": "message", "data": {} }),
                model_start(2),
            ],
        );
        projection.progress(&progress("Look at the\nparser", 0));
        let rows = projection.snapshot().rows;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].kind, RowKind::Thinking);
        assert!(rows[0].streaming);
        assert_eq!(rows[0].text, "Look at the\nparser");

        apply(
            &mut projection,
            &[step(5, "thinking", "Look at the\nparser first")],
        );
        projection.progress(&progress("Look at the\nparser", 0));
        let rows = projection.snapshot().rows;
        assert_eq!(rows[0].text, "Look at the\nparser first");
        assert_eq!(
            rows[0].elapsed_ms, None,
            "an open thought claims no duration"
        );

        apply(&mut projection, &[step(6, "text", "Done.")]);
        let rows = projection.snapshot().rows;
        assert!(!rows[0].streaming);
        assert_eq!(rows[0].elapsed_ms, Some(1000), "the span of the block");
        assert_eq!(rows[1].kind, RowKind::StreamingAssistant);
    }

    #[test]
    fn thinking_excerpts_keep_complete_original_units_across_progress_and_settlement() {
        let mut projection = Projection::default();
        let first = "先确认缓存失效边界。读取调用方后再决定是否修改。";
        apply(
            &mut projection,
            &[model_start(1), step(2, "thinking", first)],
        );
        let offset = first.chars().count() as u64;
        projection.progress(&progress("还需要核对异步任务的", offset));
        assert_eq!(
            projection.snapshot().rows[0].display.as_deref(),
            Some("读取调用方后再决定是否修改。")
        );
        projection.progress(&progress("还需要核对异步任务的生命周期。", offset));
        assert_eq!(
            projection.snapshot().rows[0].display.as_deref(),
            Some("还需要核对异步任务的生命周期。")
        );
        apply(
            &mut projection,
            &[step(
                3,
                "thinking",
                "Do not change 3.14 or src/cache.rs yet. ",
            )],
        );
        assert_eq!(
            projection.snapshot().rows[0].display.as_deref(),
            Some("Do not change 3.14 or src/cache.rs yet.")
        );
        apply(&mut projection, &[step(4, "thinking", "Still checking...")]);
        apply(&mut projection, &[step(5, "text", "Done.")]);
        let rows = projection.snapshot().rows;
        assert_eq!(
            rows[0].display.as_deref(),
            Some("Do not change 3.14 or src/cache.rs yet.")
        );
        assert_eq!(
            rows[0].text,
            format!("{first}Do not change 3.14 or src/cache.rs yet. Still checking...")
        );

        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[
                model_start(1),
                step(
                    2,
                    "thinking",
                    "Look at https://example.org/a.rs and e\u{301} 👩‍💻",
                ),
            ],
        );
        let rows = projection.snapshot().rows;
        assert_eq!(
            rows[0].display.as_deref(),
            Some("Look at https://example.org/a.rs and e\u{301} 👩‍💻…")
        );
        apply(
            &mut projection,
            &[step(3, "thinking", "\nKeep the lock free\nNext partial")],
        );
        assert_eq!(
            projection.snapshot().rows[0].display.as_deref(),
            Some("Keep the lock free")
        );

        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[model_start(1), step(2, "thinking", "visible \x1b]hidden.")],
        );
        apply(
            &mut projection,
            &[step(3, "thinking", " not a summary\x1b\\text。unfinished")],
        );
        assert_eq!(
            projection.snapshot().rows[0].display.as_deref(),
            Some("visible text。")
        );

        let mut projection = Projection::default();
        for sequence in 2..20 {
            apply(
                &mut projection,
                &[step(sequence, "thinking", &"中".repeat(2048))],
            );
        }
        let rows = projection.snapshot().rows;
        let excerpt = rows[0].display.as_deref().unwrap();
        assert!(excerpt.len() <= 1024 && excerpt.ends_with('…'));
        assert!(
            rows[0].text.len() > 100_000,
            "full reasoning is never bounded by its excerpt"
        );
        apply(
            &mut projection,
            &[step(20, "thinking", "。A new complete sentence. ")],
        );
        assert_eq!(
            projection.snapshot().rows[0].display.as_deref(),
            Some("A new complete sentence.")
        );

        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[model_start(1), step(2, "thinking", "First! \"")],
        );
        assert_eq!(
            projection.snapshot().rows[0].display.as_deref(),
            Some("First!")
        );
        apply(
            &mut projection,
            &[step(3, "thinking", "Second sentence.\" ")],
        );
        assert_eq!(
            projection.snapshot().rows[0].display.as_deref(),
            Some("\"Second sentence.\"")
        );
        apply(&mut projection, &[step(4, "thinking", "\"Third!\"")]);
        assert_eq!(
            projection.snapshot().rows[0].display.as_deref(),
            Some("\"Third!\"")
        );
    }

    #[test]
    fn progress_start_times_a_thought_before_its_first_written_event() {
        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[
                serde_json::json!({ "id": "in-1", "sequence": 1, "create_at": 1000, "type": "input", "name": "message", "data": {} }),
                model_start(2),
            ],
        );
        let open: Progress = serde_json::from_value(serde_json::json!({
            "sessionId": "s", "branchId": "main", "requestId": "r1",
            "text": "", "textOffset": 0,
            "thinking": "weigh", "thinkingOffset": 0,
            "thinkingStartedAt": 4000,
        }))
        .unwrap();
        projection.progress(&open);
        assert_eq!(projection.snapshot().rows[0].text, "weigh");

        apply(&mut projection, &[step(5, "thinking", "weigh")]);
        apply(&mut projection, &[step(6, "text", "Done.")]);
        assert_eq!(
            projection.snapshot().rows[0].elapsed_ms,
            Some(2000),
            "the producer start, not the first written event, times the block"
        );
    }

    #[test]
    fn a_tool_start_settles_a_thought_before_its_arguments_arrive() {
        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[
                serde_json::json!({ "id": "in-1", "sequence": 1, "create_at": 1000, "type": "input", "name": "message", "data": {} }),
                model_start(2),
            ],
        );
        apply(&mut projection, &[step(5, "thinking", "weigh")]);
        apply(
            &mut projection,
            &[serde_json::json!({
                "id": "tool-start-1", "sequence": 6, "create_at": 6000,
                "type": "step", "name": "tool-use-start",
                "data": { "turn_id": "t1", "request_id": "r1", "call_id": "call", "name": "echo" },
            })],
        );
        let rows = projection.snapshot().rows;
        assert!(!rows[0].streaming);
        assert_eq!(
            rows[0].elapsed_ms,
            Some(1000),
            "the thought ends when the call starts, not when its arguments finish"
        );
    }

    #[test]
    fn a_window_keeps_an_older_calls_result_and_earlier_load_supplies_its_arguments() {
        let result = serde_json::json!({"id":"result","sequence":20,"create_at":20,
            "type":"step","name":"tool-result","data":{"turn_id":"turn","request_id":"request",
            "results":[{"call_id":"call","result":{"content":"finished"}}]}});
        let mut current = Projection::default();
        apply(&mut current, &[result.clone(), result]);
        assert_eq!(current.rows().len(), 1);
        assert_eq!(current.rows()[0].result_text.as_deref(), Some("finished"));
        assert!(current.rows()[0].tool_input.is_none());
        let mut older = Projection::default();
        apply(
            &mut older,
            &[serde_json::json!({"id":"use","sequence":3,"create_at":3,
            "type":"step","name":"tool-use","data":{"turn_id":"turn","request_id":"request",
            "call":{"id":"call","name":"exec","input":{"command":"echo finished"}}}})],
        );
        current.prepend(older);
        assert_eq!(current.rows().len(), 1);
        let row = &current.rows()[0];
        assert_eq!(row.tool_name.as_deref(), Some("exec"));
        assert_eq!(row.tool_input.as_ref().unwrap()["command"], "echo finished");
        assert_eq!(row.result_text.as_deref(), Some("finished"));
        assert!(!row.pending);
    }

    #[test]
    fn a_window_resumes_reasoning_after_omitted_blocks_without_copying_the_prefix() {
        let mut projection = Projection::default();
        apply(&mut projection, &[step(100, "thinking", "visible")]);
        projection.active_output(&dim_agent_types::ActiveOutput {
            request_id: "r1".into(),
            text_characters: 500,
            thinking_characters: 1007,
        });
        projection.progress(&progress(" tail", 1007));
        assert_eq!(projection.snapshot().rows[0].text, "visible tail");
        apply(
            &mut projection,
            &[step(101, "thinking", " tail"), step(102, "text", "reply")],
        );
        projection.progress(&progress("next thought", 1012));
        let rows = projection.snapshot().rows;
        assert_eq!(rows[0].text, "visible tail");
        assert_eq!(rows[2].text, "next thought");
    }

    #[test]
    fn an_interrupted_thought_keeps_only_what_was_written() {
        let mut projection = Projection::default();
        apply(&mut projection, &[model_start(1)]);
        projection.progress(&progress("half a thought", 0));
        apply(
            &mut projection,
            &[serde_json::json!({
                "sequence": 2, "create_at": 2000, "type": "turn", "name": "end",
                "data": { "turn_id": "t1", "status": "cancelled", "reason": "user" },
            })],
        );
        let rows = projection.snapshot().rows;
        assert!(!rows[0].streaming);
        assert_eq!(rows[0].text, "");
    }

    fn output_end(sequence: u64) -> serde_json::Value {
        serde_json::json!({
            "sequence": sequence,
            "create_at": sequence * 1000,
            "type": "step",
            "name": "model-output-end",
            "data": { "turn_id": "t1", "request_id": "r1", "status": "completed", "finish_reason": "end_turn" },
        })
    }

    fn tool_use(sequence: u64, call: &str) -> serde_json::Value {
        serde_json::json!({
            "sequence": sequence,
            "create_at": sequence * 1000,
            "type": "step",
            "name": "tool-use",
            "data": { "turn_id": "t1", "request_id": "r1",
                "call": {"id": call, "name": "echo", "input": {}}},
        })
    }

    #[test]
    fn a_leading_tag_groups_into_a_thought_row_and_its_answer() {
        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[
                step_with_id(2, "text-1", "text", "<thinking>\nINNER-THOUGHT\n</think"),
                step_with_id(3, "text-1", "text", "ing>\n\nFINAL-ANSWER"),
                output_end(4),
            ],
        );
        let rows = projection.snapshot().rows;
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[0].kind, RowKind::Thinking, "{rows:?}");
        assert_eq!(rows[0].text, "\nINNER-THOUGHT\n");
        assert!(!rows[0].streaming);
        assert_eq!(rows[1].kind, RowKind::AssistantMessage, "{rows:?}");
        assert_eq!(rows[1].text, "\n\nFINAL-ANSWER");
    }

    #[test]
    fn a_streaming_tag_shows_its_thought_before_the_close() {
        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[step_with_id(2, "text-1", "text", "<thinking>partial</th")],
        );
        let rows = projection.snapshot().rows;
        let thought = rows
            .iter()
            .find(|row| row.kind == RowKind::Thinking)
            .expect("a thought row");
        assert_eq!(thought.text, "partial");
        let answer = rows
            .iter()
            .find(|row| row.kind == RowKind::StreamingAssistant)
            .expect("the answer row");
        assert_eq!(answer.text, "");
    }

    #[test]
    fn leading_whitespace_joins_the_tag_or_stays_verbatim() {
        let mut tagged = Projection::default();
        apply(
            &mut tagged,
            &[
                step_with_id(2, "text-1", "text", "\n  <thinking>w</thinking>a"),
                output_end(3),
            ],
        );
        let rows = tagged.snapshot().rows;
        assert_eq!(rows[0].text, "w");
        assert_eq!(rows[1].text, "a");

        let mut plain = Projection::default();
        apply(
            &mut plain,
            &[
                step_with_id(2, "text-1", "text", "\n  plain"),
                output_end(3),
            ],
        );
        let rows = plain.snapshot().rows;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].text, "\n  plain");
    }

    #[test]
    fn tags_that_are_not_the_reply_stay_verbatim() {
        for (reply, name) in [
            (
                "inline <thinking>not a tag</thinking> ANSWER",
                "a tag inside the text",
            ),
            ("<thinkinXmore", "a broken open tag"),
            ("<thinking>\nNEVER-CLOSED", "an unclosed section"),
            ("<thin\nSTILL-TEXT", "a split open token"),
            ("<thinking>abc</th", "an unfinished close tail"),
        ] {
            let mut projection = Projection::default();
            apply(
                &mut projection,
                &[step_with_id(2, "text-1", "text", reply), output_end(3)],
            );
            let rows = projection.snapshot().rows;
            assert_eq!(rows.len(), 1, "{name}: {rows:?}");
            assert_eq!(rows[0].kind, RowKind::AssistantMessage, "{name}: {rows:?}");
            assert_eq!(rows[0].text, reply, "{name}: {rows:?}");
        }
    }

    #[test]
    fn a_tag_split_across_history_pages_groups_as_one() {
        let mut newer = Projection::default();
        apply(
            &mut newer,
            &[
                step_with_id(5, "text-1", "text", "king>\nINNER\n</thinking>ANSWER"),
                output_end(6),
            ],
        );
        let mut older = Projection::default();
        apply(&mut older, &[step_with_id(2, "text-1", "text", "<thin")]);
        newer.prepend(older);
        let rows = newer.snapshot().rows;
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[0].kind, RowKind::Thinking, "{rows:?}");
        assert_eq!(rows[0].text, "\nINNER\n");
        assert_eq!(rows[1].text, "ANSWER");
    }

    #[test]
    fn a_literal_prefix_stays_literal_across_pages() {
        let mut newer = Projection::default();
        apply(
            &mut newer,
            &[
                step_with_id(5, "text-1", "text", "thinking>inside</thinking> rest"),
                output_end(6),
            ],
        );
        let mut older = Projection::default();
        apply(&mut older, &[step_with_id(2, "text-1", "text", "plain <")]);
        newer.prepend(older);
        let rows = newer.snapshot().rows;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].text, "plain <thinking>inside</thinking> rest");
    }

    #[test]
    fn a_delta_starting_with_a_tag_never_reopens_the_scan() {
        for prefix in ["<thinking>", "<thin", "<"] {
            let tail = match prefix {
                "<thinking>" => "quoted</thinking> as an example",
                "<thin" => "king>quoted</thinking> as an example",
                _ => "thinking>quoted</thinking> as an example",
            };
            let mut projection = Projection::default();
            apply(
                &mut projection,
                &[
                    step_with_id(2, "text-1", "text", "The reply opens with "),
                    step_with_id(3, "text-1", "text", prefix),
                    step_with_id(4, "text-1", "text", tail),
                    output_end(5),
                ],
            );
            let rows = projection.snapshot().rows;
            assert_eq!(rows.len(), 1, "{prefix}: {rows:?}");
            assert_eq!(
                rows[0].kind,
                RowKind::AssistantMessage,
                "{prefix}: {rows:?}"
            );
            assert_eq!(
                rows[0].text, "The reply opens with <thinking>quoted</thinking> as an example",
                "{prefix}: {rows:?}"
            );
        }
    }

    #[test]
    fn delta_boundaries_never_change_the_projected_rows() {
        let replies = [
            "<thinking>\nINNER\n</thinking>\n\nFINAL",
            "<thinking>\nNEVER-CLOSED",
            "<thin\nSTILL-TEXT",
            "The reply opens with <thinking>quoted</thinking> as an example",
            "\n  <thinking>w</thinking>a",
        ];
        for reply in replies {
            let mut whole = Projection::default();
            apply(
                &mut whole,
                &[step_with_id(2, "text-1", "text", reply), output_end(3)],
            );
            let expected: Vec<(RowKind, String)> = whole
                .snapshot()
                .rows
                .iter()
                .map(|row| (row.kind, row.text.clone()))
                .collect();
            for at in 0..reply.len() {
                let mut split = Projection::default();
                apply(
                    &mut split,
                    &[
                        step_with_id(2, "text-1", "text", &reply[..at]),
                        step_with_id(3, "text-1", "text", &reply[at..]),
                        output_end(4),
                    ],
                );
                let rows: Vec<(RowKind, String)> = split
                    .snapshot()
                    .rows
                    .iter()
                    .map(|row| (row.kind, row.text.clone()))
                    .collect();
                assert_eq!(rows, expected, "{reply:?} split at byte {at}");
            }
            for first in [1, reply.len() / 3, reply.len() / 2] {
                for second in [reply.len() / 2 + 1, reply.len() * 2 / 3, reply.len() - 1] {
                    if first >= second {
                        continue;
                    }
                    let mut split = Projection::default();
                    apply(
                        &mut split,
                        &[
                            step_with_id(2, "text-1", "text", &reply[..first]),
                            step_with_id(3, "text-1", "text", &reply[first..second]),
                            step_with_id(4, "text-1", "text", &reply[second..]),
                            output_end(5),
                        ],
                    );
                    let rows: Vec<(RowKind, String)> = split
                        .snapshot()
                        .rows
                        .iter()
                        .map(|row| (row.kind, row.text.clone()))
                        .collect();
                    assert_eq!(
                        rows, expected,
                        "{reply:?} split at bytes {first} and {second}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_mid_tag_page_join_keeps_the_literal_text_whole() {
        let mut newer = Projection::default();
        apply(
            &mut newer,
            &[
                step_with_id(5, "text-1", "text", "king>first</thinking> "),
                step_with_id(6, "text-1", "text", "The reply opens with "),
                step_with_id(
                    7,
                    "text-1",
                    "text",
                    "<thinking>quoted</thinking> as an example",
                ),
                output_end(8),
            ],
        );
        let mut older = Projection::default();
        apply(
            &mut older,
            &[step_with_id(2, "text-1", "text", "Lead <thin")],
        );
        newer.prepend(older);
        let rows = newer.snapshot().rows;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(
            rows[0].text,
            "Lead <thinking>first</thinking> The reply opens with <thinking>quoted</thinking> as an example",
            "{rows:?}"
        );
    }

    #[test]
    fn tagged_text_blocks_apart_from_a_tool_use_scan_their_own_beginnings() {
        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[
                step_with_id(2, "text-1", "text", "<thinking>x</thinking>answer1"),
                tool_use(3, "call"),
                step_with_id(4, "text-2", "text", "<thinking>y</thinking>answer2"),
                output_end(5),
            ],
        );
        let rows = projection.snapshot().rows;
        let rows: Vec<(RowKind, String)> = rows
            .iter()
            .map(|row| (row.kind, row.text.clone()))
            .collect();
        assert_eq!(
            rows,
            vec![
                (RowKind::Thinking, "x".to_owned()),
                (RowKind::AssistantMessage, "answer1".to_owned()),
                (RowKind::ToolCall, String::new()),
                (RowKind::Thinking, "y".to_owned()),
                (RowKind::AssistantMessage, "answer2".to_owned()),
            ],
            "{rows:?}"
        );
    }

    #[test]
    fn plain_text_after_a_tool_use_lands_on_its_own_row_verbatim() {
        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[
                step_with_id(2, "text-1", "text", "<thinking>x</thinking>answer1"),
                tool_use(3, "call"),
                step_with_id(4, "text-2", "text", "plain answer2"),
                output_end(5),
            ],
        );
        let rows = projection.snapshot().rows;
        let rows: Vec<(RowKind, String)> = rows
            .iter()
            .map(|row| (row.kind, row.text.clone()))
            .collect();
        assert_eq!(
            rows,
            vec![
                (RowKind::Thinking, "x".to_owned()),
                (RowKind::AssistantMessage, "answer1".to_owned()),
                (RowKind::ToolCall, String::new()),
                (RowKind::AssistantMessage, "plain answer2".to_owned()),
            ],
            "{rows:?}"
        );
    }

    #[test]
    fn a_page_split_across_a_tool_use_keeps_the_text_blocks_apart() {
        for boundary_before_use in [true, false] {
            let first = [
                step_with_id(2, "text-1", "text", "<thinking>x</thinking>answer1"),
                tool_use(3, "call"),
            ];
            let second = [
                step_with_id(4, "text-2", "text", "<thinking>y</thinking>answer2"),
                output_end(5),
            ];
            let (older_events, newer_events) = if boundary_before_use {
                (&first[..1], &second[..])
            } else {
                (&first[..], &second[..])
            };
            let mut older = Projection::default();
            apply(&mut older, older_events);
            let mut newer = Projection::default();
            if boundary_before_use {
                apply(&mut newer, &[first[1].clone()]);
            }
            apply(&mut newer, newer_events);
            newer.prepend(older);
            let rows = newer.snapshot().rows;
            let rows: Vec<(RowKind, String)> = rows
                .iter()
                .map(|row| (row.kind, row.text.clone()))
                .collect();
            assert_eq!(
                rows,
                vec![
                    (RowKind::Thinking, "x".to_owned()),
                    (RowKind::AssistantMessage, "answer1".to_owned()),
                    (RowKind::ToolCall, String::new()),
                    (RowKind::Thinking, "y".to_owned()),
                    (RowKind::AssistantMessage, "answer2".to_owned()),
                ],
                "boundary_before_use={boundary_before_use}: {rows:?}"
            );
        }
    }

    #[test]
    fn a_closed_grouped_row_stays_apart_from_the_literal_text_after_it() {
        let mut older = Projection::default();
        apply(
            &mut older,
            &[
                step_with_id(2, "text-1", "text", "<thinking>x</thinking>answer1"),
                tool_use(3, "call"),
            ],
        );
        let mut newer = Projection::default();
        apply(
            &mut newer,
            &[
                step_with_id(4, "text-2", "text", "plain lead"),
                output_end(5),
            ],
        );
        newer.prepend(older);
        let rows = newer.snapshot().rows;
        let rows: Vec<(RowKind, String)> = rows
            .iter()
            .map(|row| (row.kind, row.text.clone()))
            .collect();
        assert_eq!(
            rows,
            vec![
                (RowKind::Thinking, "x".to_owned()),
                (RowKind::AssistantMessage, "answer1".to_owned()),
                (RowKind::ToolCall, String::new()),
                (RowKind::AssistantMessage, "plain lead".to_owned()),
            ],
            "{rows:?}"
        );
    }

    #[test]
    fn a_thought_between_text_blocks_starts_a_block_that_scans_anew() {
        let events = [
            step_with_id(2, "text-1", "text", "<thinking>x</thinking>answer1"),
            thinking_step(3, "th-1", "r1", "a thought"),
            step_with_id(4, "text-2", "text", "<thinking>y</thinking>answer"),
            step(5, "text", "2 continues"),
            output_end(6),
        ];
        let mut live = Projection::default();
        apply(&mut live, &events);
        let rows = live.snapshot().rows;
        let rows: Vec<(RowKind, String, String)> = rows
            .iter()
            .map(|row| (row.kind, row.text.clone(), row.row_id.clone()))
            .collect();
        assert_eq!(
            rows,
            vec![
                (
                    RowKind::Thinking,
                    "x".to_owned(),
                    "scan-thought-assistant-text-1".to_owned()
                ),
                (
                    RowKind::AssistantMessage,
                    "answer1".to_owned(),
                    "assistant-text-1".to_owned()
                ),
                (
                    RowKind::Thinking,
                    "a thought".to_owned(),
                    "thinking-th-1".to_owned()
                ),
                (
                    RowKind::Thinking,
                    "y".to_owned(),
                    "scan-thought-assistant-text-2".to_owned()
                ),
                (
                    RowKind::AssistantMessage,
                    "answer2 continues".to_owned(),
                    "assistant-text-2".to_owned()
                ),
            ],
            "{rows:?}"
        );
        let merged = project_split(&events, &[3]);
        assert_eq!(shapes(&merged), shapes(&live));
    }

    #[test]
    fn a_prepend_keeps_each_block_keyed_by_its_first_event() {
        let mut newer = Projection::default();
        apply(
            &mut newer,
            &[
                step(3, "text", "inking>answer1"),
                tool_use(4, "c1"),
                step_with_id(5, "text-b", "text", "<thinking>b</thinking>answerB"),
                tool_use(6, "c2"),
                step_with_id(7, "text-c", "text", "plainC"),
                output_end(8),
            ],
        );
        let before: Vec<String> = newer
            .snapshot()
            .rows
            .iter()
            .map(|row| row.row_id.clone())
            .collect();
        assert!(
            before.contains(&"assistant-text-b".to_owned()),
            "{before:?}"
        );
        assert!(
            before.contains(&"assistant-text-c".to_owned()),
            "{before:?}"
        );
        let mut older = Projection::default();
        apply(
            &mut older,
            &[step_with_id(2, "text-1", "text", "<thinking>one</th")],
        );
        newer.prepend(older);
        let rows = newer.snapshot().rows;
        let boundary = rows
            .iter()
            .find(|row| row.row_id == "assistant-text-1")
            .unwrap_or_else(|| panic!("the merged block carries its first event's id: {rows:?}"));
        assert_eq!(boundary.text, "answer1");
        assert_eq!(
            boundary.provisional_id.as_deref(),
            Some("assistant-r1"),
            "the ordinal the fragment streamed under crosses as provisional"
        );
        let after: Vec<String> = rows.iter().map(|row| row.row_id.clone()).collect();
        assert!(
            after.contains(&"assistant-text-b".to_owned()),
            "the deeper block keeps its key across the prepend: {after:?}"
        );
        assert!(
            after.contains(&"assistant-text-c".to_owned()),
            "the deeper block keeps its key across the prepend: {after:?}"
        );
        let mut live = Projection::default();
        apply(
            &mut live,
            &[
                step_with_id(2, "text-1", "text", "<thinking>one</th"),
                step(3, "text", "inking>answer1"),
                tool_use(4, "c1"),
                step_with_id(5, "text-b", "text", "<thinking>b</thinking>answerB"),
                tool_use(6, "c2"),
                step_with_id(7, "text-c", "text", "plainC"),
                output_end(8),
            ],
        );
        assert_eq!(shapes(&newer), shapes(&live));
    }

    #[test]
    fn a_streaming_scan_consumes_each_byte_once() {
        let mut reply = String::from("<thinking>");
        for piece in 0..128 {
            reply.push_str(&format!("reasoning piece {piece} of the reply, "));
        }
        reply.push_str("</thinking>and the final answer");
        let deltas: Vec<&str> = reply
            .as_bytes()
            .chunks(7)
            .map(str::from_utf8)
            .collect::<Result<_, _>>()
            .unwrap();
        super::tags::take_scanned_bytes();
        let mut projection = Projection::default();
        for (piece, delta) in deltas.iter().enumerate() {
            apply(
                &mut projection,
                &[step_with_id(2 + piece as u64, "text-1", "text", delta)],
            );
        }
        apply(&mut projection, &[output_end(2 + deltas.len() as u64)]);
        let scanned = super::tags::take_scanned_bytes();
        let bound = (reply.len() + deltas.len() * ("</thinking>".len() - 1)) as u64;
        assert!(
            scanned <= bound,
            "scanned {scanned} bytes for {} bytes in {} deltas, bound {bound}",
            reply.len(),
            deltas.len()
        );
        let rows = projection.snapshot().rows;
        let thought = rows
            .iter()
            .find(|row| row.kind == RowKind::Thinking)
            .expect("the tag groups");
        assert!(thought.text.starts_with("reasoning piece 0"));
        assert!(rows.iter().any(|row| row.text == "and the final answer"));
    }

    #[test]
    fn a_page_that_starts_inside_a_block_keeps_its_leading_tag_literal() {
        for reply in [
            "<thinking>example</thinking> after the block began",
            "<thinking>never closed by the model",
        ] {
            let mut projection = Projection::default();
            apply(
                &mut projection,
                &[step_with_id(2, "text-1", "text", reply), output_end(3)],
            );
            projection.missing_history("main");
            let rows = projection.snapshot().rows;
            let rows: Vec<(RowKind, String)> = rows
                .iter()
                .map(|row| (row.kind, row.text.clone()))
                .collect();
            assert_eq!(
                rows,
                vec![(RowKind::AssistantMessage, reply.to_owned())],
                "{reply:?}: the fragment is its literal bytes: {rows:?}"
            );
        }
    }

    #[test]
    fn an_earlier_page_that_holds_the_start_groups_the_joined_block() {
        let mut newer = Projection::default();
        apply(
            &mut newer,
            &[step_with_id(5, "text-2", "text", " more"), output_end(6)],
        );
        newer.missing_history("main");
        let literal = newer.snapshot().rows;
        assert_eq!(
            literal
                .iter()
                .map(|row| (row.kind, row.text.clone()))
                .collect::<Vec<_>>(),
            vec![(RowKind::AssistantMessage, " more".to_owned())],
            "the fragment shows its bytes before the earlier page arrives: {literal:?}"
        );

        let mut older = Projection::default();
        apply(
            &mut older,
            &[
                model_start(1),
                step_with_id(2, "text-1", "text", "<thinking>x</thinking>answer"),
            ],
        );
        newer.prepend(older);
        let rows = newer.snapshot().rows;
        let rows: Vec<(RowKind, String, String)> = rows
            .iter()
            .map(|row| (row.kind, row.text.clone(), row.row_id.clone()))
            .collect();
        assert_eq!(
            rows,
            vec![
                (
                    RowKind::Thinking,
                    "x".to_owned(),
                    "scan-thought-assistant-text-1".to_owned()
                ),
                (
                    RowKind::AssistantMessage,
                    "answer more".to_owned(),
                    "assistant-text-1".to_owned()
                ),
            ],
            "the joined block groups from its first page: {rows:?}"
        );
        let rows = newer.snapshot().rows;
        assert_eq!(
            rows[1].provisional_id.as_deref(),
            Some("assistant-text-2"),
            "the fragment's id crosses as provisional"
        );
        assert_eq!(
            rows[1].text_revision, 1,
            "the join rewrote the answer, and a rewrite is signaled"
        );
    }

    #[test]
    fn a_join_that_brings_a_row_keeps_the_start_state_the_page_replayed() {
        let mut newer = Projection::default();
        apply(&mut newer, &[text_step(5, "r2-t1", "r2", "later answer")]);
        newer.missing_history("main");

        let mut older = Projection::default();
        apply(
            &mut older,
            &[
                step_with_id(3, "text-2", "text", "<thinking>literal</thinking> tail"),
                output_end(4),
            ],
        );
        newer.prepend(older);
        newer.missing_history("main");
        let rows = newer.snapshot().rows;
        let a: Vec<(RowKind, String)> = rows
            .iter()
            .filter(|row| row.text.contains("literal"))
            .map(|row| (row.kind, row.text.clone()))
            .collect();
        assert_eq!(
            a,
            vec![(
                RowKind::AssistantMessage,
                "<thinking>literal</thinking> tail".to_owned()
            )],
            "the row the page brought alone keeps its unseen start literal: {rows:?}"
        );

        let mut oldest = Projection::default();
        apply(&mut oldest, &[step_with_id(2, "text-1", "text", "示例：")]);
        newer.prepend(oldest);
        newer.whole_history("main");
        let rows = newer.snapshot().rows;
        let a: Vec<(RowKind, String, String)> = rows
            .iter()
            .filter(|row| row.text.contains("literal"))
            .map(|row| (row.kind, row.row_id.clone(), row.text.clone()))
            .collect();
        assert_eq!(
            a,
            vec![(
                RowKind::AssistantMessage,
                "assistant-text-1".to_owned(),
                "示例：<thinking>literal</thinking> tail".to_owned()
            )],
            "the page that brings the start joins the whole block: {rows:?}"
        );
    }

    #[test]
    fn a_prepend_keeps_the_expanded_thought_of_a_later_block() {
        let mut newer = Projection::default();
        apply(
            &mut newer,
            &[
                step_with_id(5, "text-a", "text", "first answer"),
                tool_use(6, "c1"),
                step_with_id(
                    7,
                    "text-b",
                    "text",
                    "<thinking>thought-b</thinking>answer-b",
                ),
                output_end(8),
            ],
        );
        let before: Vec<(RowKind, String, String)> = newer
            .snapshot()
            .rows
            .iter()
            .map(|row| (row.kind, row.row_id.clone(), row.text.clone()))
            .collect();
        assert!(
            before.iter().any(|(kind, id, text)| {
                *kind == RowKind::Thinking
                    && id == "scan-thought-assistant-text-b"
                    && text == "thought-b"
            }),
            "{before:?}"
        );

        let mut older = Projection::default();
        apply(
            &mut older,
            &[
                turn_start(1),
                model_start(2),
                step_with_id(3, "text-earlier", "text", "earlier answer"),
                tool_use(4, "c0"),
                step_with_id(5, "text-start", "text", "prose "),
            ],
        );
        newer.prepend(older);
        let after: Vec<(RowKind, String, String)> = newer
            .snapshot()
            .rows
            .iter()
            .map(|row| (row.kind, row.row_id.clone(), row.text.clone()))
            .collect();
        assert!(
            after.iter().any(|(kind, id, text)| {
                *kind == RowKind::Thinking
                    && id == "scan-thought-assistant-text-b"
                    && text == "thought-b"
            }),
            "the expanded block keeps its rows: {after:?}"
        );
        assert!(
            after.iter().any(|(kind, id, text)| {
                *kind == RowKind::AssistantMessage && id == "assistant-text-b" && text == "answer-b"
            }),
            "the block keeps its answer: {after:?}"
        );
        assert!(
            after
                .iter()
                .any(|(_, _, text)| text == "prose first answer"),
            "the older fragment joins the block before it: {after:?}"
        );
    }

    #[test]
    fn only_a_boundary_of_the_block_establishes_its_start() {
        let tag = "<thinking>x</thinking>answer";
        let cases: Vec<(&str, serde_json::Value, bool)> = vec![
            ("turn start", turn_start(1), true),
            ("model start", model_start(1), true),
            ("thought", thinking_step(1, "th-1", "r1", "a thought"), true),
            ("queued input", queued_input(1, "steer"), false),
            ("background exec", exec_started(1), false),
            ("delegation", collaboration_request(1), false),
        ];
        for (what, boundary, established) in cases {
            let mut projection = Projection::default();
            apply(
                &mut projection,
                &[
                    boundary,
                    step_with_id(2, "text-1", "text", tag),
                    output_end(3),
                ],
            );
            projection.missing_history("main");
            let rows = projection.snapshot().rows;
            let text = rows
                .iter()
                .find(|row| {
                    matches!(
                        row.kind,
                        RowKind::AssistantMessage | RowKind::StreamingAssistant
                    )
                })
                .expect("the reply draws a text row");
            let thought = rows.iter().find(|row| row.kind == RowKind::Thinking);
            if established {
                assert_eq!(text.text, "answer", "{what}: the tag groups: {rows:?}");
                assert!(thought.is_some(), "{what}: the tag groups: {rows:?}");
            } else {
                assert_eq!(
                    text.text, tag,
                    "{what}: the block's start is not visible: {rows:?}"
                );
                assert!(thought.is_none(), "{what}: nothing groups: {rows:?}");
            }
        }
    }

    #[test]
    fn a_tool_use_start_ends_the_text_block_before_it() {
        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[
                model_start(1),
                step_with_id(2, "text-1", "text", "answer1"),
                tool_use_start(3, "c1"),
                step_with_id(4, "text-2", "text", "<thinking>y</thinking>answer2"),
                output_end(5),
            ],
        );
        let rows = projection.snapshot().rows;
        let rows: Vec<(RowKind, String)> = rows
            .iter()
            .map(|row| (row.kind, row.text.clone()))
            .collect();
        assert_eq!(
            rows,
            vec![
                (RowKind::AssistantMessage, "answer1".to_owned()),
                (RowKind::Thinking, "y".to_owned()),
                (RowKind::AssistantMessage, "answer2".to_owned()),
            ],
            "{rows:?}"
        );
    }

    #[test]
    fn a_scan_thought_carries_a_bounded_excerpt_for_the_folded_row() {
        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[
                model_start(1),
                step_with_id(
                    2,
                    "text-1",
                    "text",
                    "<thinking>first line\nsecond line\n</thinking>answer",
                ),
            ],
        );
        let rows = projection.snapshot().rows;
        let thought = rows
            .iter()
            .find(|row| row.kind == RowKind::Thinking)
            .expect("the tag groups");
        assert_eq!(thought.display.as_deref(), Some("second line"));

        let long = "x".repeat(4000);
        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[
                model_start(1),
                step_with_id(
                    2,
                    "text-1",
                    "text",
                    &format!("<thinking>{long}</thinking>answer"),
                ),
            ],
        );
        let rows = projection.snapshot().rows;
        let thought = rows
            .iter()
            .find(|row| row.kind == RowKind::Thinking)
            .expect("the tag groups");
        let excerpt = thought
            .display
            .as_deref()
            .expect("the folded row shows an excerpt");
        assert!(
            excerpt.ends_with('…'),
            "a clipped body says so: {excerpt:?}"
        );
        assert!(
            excerpt.len() <= 1024 + '…'.len_utf8(),
            "{} bytes",
            excerpt.len()
        );
    }

    fn turn_start(sequence: u64) -> serde_json::Value {
        serde_json::json!({
            "sequence": sequence,
            "create_at": sequence * 1000,
            "type": "turn",
            "name": "start",
            "data": {"turn_id": "t1"},
        })
    }

    fn tool_use_start(sequence: u64, call: &str) -> serde_json::Value {
        serde_json::json!({
            "sequence": sequence,
            "create_at": sequence * 1000,
            "type": "step",
            "name": "tool-use-start",
            "data": {"turn_id": "t1", "request_id": "r1", "call_id": call, "name": "echo"},
        })
    }

    fn queued_input(sequence: u64, text: &str) -> serde_json::Value {
        serde_json::json!({
            "sequence": sequence,
            "create_at": sequence * 1000,
            "type": "input",
            "name": "message",
            "data": {"user": {"content": [{"type": "text", "text": text}]}, "mode": "queue"},
        })
    }

    fn exec_started(sequence: u64) -> serde_json::Value {
        serde_json::json!({
            "sequence": sequence,
            "create_at": sequence * 1000,
            "type": "exec",
            "name": "started",
            "data": {"turn_id": "t1", "request_id": "r1", "call_id": "c1",
                "task_id": "task-1", "description": "sleep", "output_path": "out.log"},
        })
    }

    fn collaboration_request(sequence: u64) -> serde_json::Value {
        serde_json::json!({
            "sequence": sequence,
            "create_at": sequence * 1000,
            "type": "collaboration",
            "name": "request",
            "data": {"turn_id": "t1", "request_id": "r1", "call_id": "c1",
                "target": {"kind": "agent", "agent_id": "member"}, "prompt": "look"},
        })
    }

    fn raw_input(sequence: u64, text: &str, mode: &str) -> serde_json::Value {
        serde_json::json!({
            "sequence": sequence,
            "create_at": sequence * 1000,
            "type": "input",
            "name": "message",
            "data": {"blocks": [{"type": "raw", "text": text}], "mode": mode},
        })
    }

    fn line_event(sequence: u64, name: &str, data: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "sequence": sequence,
            "create_at": sequence * 1000,
            "type": "branch",
            "name": name,
            "data": data,
        })
    }

    fn user_says(sequence: u64, text: &str) -> serde_json::Value {
        serde_json::json!({
            "id": format!("in-{sequence}"), "sequence": sequence, "create_at": sequence * 1000,
            "type": "input", "name": "message",
            "data": {"user": {"content": [{"type": "text", "text": text}]}},
        })
    }

    fn line_created(sequence: u64, branch: &str, at: u64) -> serde_json::Value {
        line_event(
            sequence,
            "create",
            serde_json::json!({
                "at": {"kind": "sequence", "sequence": at},
                "source": {"kind": "tool", "turn_id": "t1", "request_id": "r1", "call_id": "c1"},
                "branch": branch,
                "prompt": "parser race",
            }),
        )
    }

    #[test]
    fn opening_a_line_keeps_the_cut_folded_from_its_creation() {
        let mut main = Projection::default();
        apply(
            &mut main,
            &[
                user_says(1, "find the leak"),
                user_says(2, "try the parser"),
                line_created(3, "b-7c", 2),
            ],
        );
        assert_eq!(
            main.line_views()[0].cut,
            Some(LineCut {
                sequence: 2,
                messages: 2,
            })
        );
        main.directory(&dim_client::wire::BranchEntry {
            purpose: Some("parser race".into()),
            cut_messages: None,
            end: None,
            branch_id: "b-7c".into(),
            parent_branch_id: Some("main".into()),
            branch_point: Some(2),
            state: "open".into(),
            head: 3,
            title: None,
        });
        assert_eq!(
            main.line_views()[0].cut,
            Some(LineCut {
                sequence: 2,
                messages: 2,
            }),
            "a detail row with no count does not drop the folded one"
        );
    }

    #[test]
    fn a_directory_row_gains_the_cut_when_the_parent_history_arrives() {
        let mut main = Projection::default();
        main.directory(&dim_client::wire::BranchEntry {
            purpose: None,
            cut_messages: None,
            end: None,
            branch_id: "b-7c".into(),
            parent_branch_id: Some("main".into()),
            branch_point: Some(2),
            state: "open".into(),
            head: 3,
            title: None,
        });
        assert_eq!(main.line_views()[0].cut, None);
        for event in [
            user_says(1, "find the leak"),
            user_says(2, "try the parser"),
            line_created(3, "b-7c", 2),
        ] {
            let event: Event = serde_json::from_value(event).unwrap();
            main.replay("main", &event);
        }
        assert_eq!(
            main.line_views()[0].cut,
            Some(LineCut {
                sequence: 2,
                messages: 2,
            }),
            "attach counts the parent's messages at the line's creation"
        );
    }

    #[test]
    fn a_cut_of_a_line_the_list_does_not_hold_shows_no_count() {
        let mut main = Projection::default();
        let create: Event = serde_json::from_value(line_created(12, "b-90", 10)).unwrap();
        main.apply("b-7c", &create);
        assert_eq!(
            main.line_views()[0].cut,
            None,
            "b-7c is not listed, so what b-90 inherits is unknown"
        );
    }

    #[test]
    fn a_cut_counts_the_history_a_window_holds_without_the_branch_start() {
        let mut main = Projection::default();
        apply(
            &mut main,
            &[user_says(2, "try the parser"), line_created(3, "b-7c", 2)],
        );
        assert_eq!(
            main.line_views()[0].cut,
            Some(LineCut {
                sequence: 2,
                messages: 1,
            }),
            "a transcript page leaves the branch start out, and still counts"
        );
    }

    #[test]
    fn a_cut_counts_nothing_while_the_parent_history_misses_its_start() {
        let mut main = Projection::default();
        main.missing_history("main");
        apply(
            &mut main,
            &[user_says(2, "try the parser"), line_created(3, "b-7c", 1)],
        );
        assert_eq!(
            main.line_views()[0].cut,
            None,
            "the parent's first message is outside the loaded window"
        );
    }

    #[test]
    fn an_earlier_read_that_reaches_the_start_completes_the_count_of_a_cut() {
        let mut main = Projection::default();
        main.missing_history("main");
        apply(
            &mut main,
            &[user_says(5, "carry on"), line_created(6, "b-7c", 5)],
        );
        assert_eq!(main.line_views()[0].cut, None);
        let older: Event = serde_json::from_value(user_says(2, "find the leak")).unwrap();
        main.line_event("main", &older);
        main.whole_history("main");
        assert_eq!(
            main.line_views()[0].cut,
            Some(LineCut {
                sequence: 5,
                messages: 2,
            }),
            "the page that reaches the branch start completes the count"
        );
    }

    #[test]
    fn history_read_later_counts_a_line_the_directory_already_listed() {
        let mut main = Projection::default();
        main.directory(&dim_client::wire::BranchEntry {
            purpose: None,
            cut_messages: None,
            end: None,
            branch_id: "b-7c".into(),
            parent_branch_id: Some("main".into()),
            branch_point: Some(5),
            state: "open".into(),
            head: 6,
            title: None,
        });
        main.missing_history("main");
        apply(&mut main, &[user_says(6, "carry on")]);
        assert_eq!(main.line_views()[0].cut, None);
        for event in [user_says(2, "find the leak"), line_created(5, "b-7c", 5)] {
            let event: Event = serde_json::from_value(event).unwrap();
            main.line_event("main", &event);
        }
        main.whole_history("main");
        assert_eq!(
            main.line_views()[0].cut,
            Some(LineCut {
                sequence: 5,
                messages: 1,
            }),
            "history read later counts a line the directory already listed"
        );
    }

    fn page_orders(pages: &[(usize, usize)]) -> Vec<Vec<(usize, usize)>> {
        if pages.len() <= 1 {
            return vec![pages.to_vec()];
        }
        let mut orders = Vec::new();
        for (index, page) in pages.iter().enumerate() {
            let mut rest = pages.to_vec();
            rest.remove(index);
            for mut order in page_orders(&rest) {
                order.insert(0, *page);
                orders.push(order);
            }
        }
        orders
    }

    #[test]
    fn a_cut_counts_the_same_however_its_history_is_paged() {
        let withdrawal = |sequence: u64, input: &str| {
            serde_json::json!({
                "id": format!("deleted-{sequence}"), "sequence": sequence,
                "create_at": sequence * 1000, "type": "input", "name": "deleted",
                "data": {"input_id": input},
            })
        };
        let events: Vec<Event> = [
            user_says(1, "first ask"),
            user_says(2, "second ask"),
            line_created(3, "b-a", 2),
            withdrawal(4, "in-1"),
            line_created(5, "b-b", 4),
        ]
        .into_iter()
        .map(|event| serde_json::from_value(event).expect("an event"))
        .collect();

        let counted = |projection: &Projection| {
            ["b-a", "b-b"].map(|id| {
                projection
                    .line_views()
                    .iter()
                    .find(|line| line.id == id)
                    .and_then(|line| line.cut)
            })
        };
        let mut whole = Projection::default();
        for event in &events {
            whole.apply("main", event);
        }
        let expected = counted(&whole);
        assert_eq!(
            expected,
            [
                Some(LineCut {
                    sequence: 2,
                    messages: 2,
                }),
                Some(LineCut {
                    sequence: 4,
                    messages: 1,
                }),
            ],
            "the first cut keeps the later-withdrawn message; the second leaves the earlier-withdrawn one out"
        );

        let run = |pages: &[(usize, usize)]| {
            let mut projection = Projection::default();
            projection.missing_history("main");
            for &(start, end) in pages {
                for event in &events[start..=end] {
                    projection.line_event("main", event);
                }
            }
            projection.whole_history("main");
            assert_eq!(
                counted(&projection),
                expected,
                "pages {pages:?} count what a complete read counts"
            );
            for &(start, end) in pages {
                for event in &events[start..=end] {
                    projection.line_event("main", event);
                }
            }
            assert_eq!(
                counted(&projection),
                expected,
                "the pages {pages:?} again count nothing twice"
            );
            projection.missing_history("main");
            assert_eq!(
                counted(&projection),
                [None, None],
                "a history that lost a page counts every cut as unknown"
            );
            for &(start, end) in pages {
                for event in &events[start..=end] {
                    projection.line_event("main", event);
                }
            }
            projection.whole_history("main");
            assert_eq!(
                counted(&projection),
                expected,
                "the pages that fill the gap count what a complete read counts"
            );
        };

        let ranges: Vec<(usize, usize)> = (0..events.len())
            .flat_map(|start| (start..events.len()).map(move |end| (start, end)))
            .collect();
        let mut deliveries = 0;
        for boundaries in 0u32..(1 << (events.len() - 1)) {
            let mut pages = Vec::new();
            let mut start = 0;
            for end in 0..events.len() {
                if end == events.len() - 1 || boundaries & (1 << end) != 0 {
                    pages.push((start, end));
                    start = end + 1;
                }
            }
            for order in page_orders(&pages) {
                run(&order);
                deliveries += 1;
            }
        }
        for first in &ranges {
            for second in &ranges {
                for third in &ranges {
                    let pages = [*first, *second, *third];
                    if !(0..events.len())
                        .all(|at| pages.iter().any(|(start, end)| *start <= at && at <= *end))
                    {
                        continue;
                    }
                    run(&pages);
                    deliveries += 1;
                }
            }
        }
        assert_eq!(
            deliveries, 1642,
            "every split in every order, plus every delivery of up to three overlapping or repeated pages"
        );
    }

    #[test]
    fn a_message_is_received_by_the_line_it_names_and_shown_once() {
        let mut line = Projection::for_branch("b-7c");
        line.apply(
            "b-7c",
            &serde_json::from_value(raw_input(
                4,
                "<dim-branch-message from=\"main\" to=\"b-7c\">\nStop on parser.rs.\n</dim-branch-message>",
                "steer",
            ))
            .unwrap(),
        );
        let rows = line.snapshot().rows;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, RowKind::Status);
        assert_eq!(rows[0].text, "◂ from main (steer)  Stop on parser.rs.");
        let mut other = Projection::for_branch("b-91");
        other.apply(
            "b-91",
            &serde_json::from_value(raw_input(4, "anything", "queue")).unwrap(),
        );
        assert!(other.snapshot().rows.is_empty());
        let mut main = Projection::default();
        apply(
            &mut main,
            &[raw_input(
                5,
                "<dim-branch-ended branch=\"b-02\">\nLine b-02 was ended from outside its own line, by the user or a host operation. It no longer receives messages; read it if you need what it did.\n</dim-branch-ended>",
                "steer",
            )],
        );
        apply(
            &mut main,
            &[raw_input(
                6,
                "<dim-branch-idle branch=\"b-7c\" status=\"completed\">\nLine b-7c's turn ended (completed) without a message to you, and b-7c is waiting. Read it if you need its state; message it with mode \"steer\" to give it more work, or leave it.\n</dim-branch-idle>",
                "steer",
            )],
        );
        let rows = main.snapshot().rows;
        assert_eq!(rows[0].text, "◂ b-02 ended");
        assert_eq!(rows[1].text, "◂ b-7c is waiting (completed)");
        let mut escaped = Projection::default();
        apply(
            &mut escaped,
            &[raw_input(
                7,
                "<dim-branch-message from=\"b-7c\" to=\"main\">\na &amp;&amp; b &lt;Vec&lt;u8&gt;&gt;\n</dim-branch-message>",
                "steer",
            )],
        );
        let rows = escaped.snapshot().rows;
        assert_eq!(rows[0].text, "◂ from b-7c (steer)  a && b <Vec<u8>>");
    }

    #[test]
    fn the_line_list_follows_creation_and_end() {
        let mut main = Projection::default();
        let create = |sequence, branch: &str, prompt: &str| {
            line_event(
                sequence,
                "create",
                serde_json::json!({
                    "at": {"kind": "sequence", "sequence": sequence - 1},
                    "source": {"kind": "tool", "turn_id": "t1", "request_id": "r1", "call_id": "c1"},
                    "branch": branch,
                    "prompt": prompt,
                }),
            )
        };
        let said = |sequence: u64, id: &str, text: &str| {
            serde_json::json!({
                "id": id, "sequence": sequence, "create_at": sequence * 1000, "type": "input", "name": "message",
                "data": {"user": {"content": [{"type": "text", "text": text}]}},
            })
        };
        let applied = |sequence: u64, id: &str| {
            serde_json::json!({
                "id": format!("ap-{sequence}"), "sequence": sequence, "create_at": sequence * 1000,
                "type": "input", "name": "applied", "data": {"input_id": id},
            })
        };
        apply(
            &mut main,
            &[
                said(1, "in-1", "find the leak"),
                said(2, "in-2", "try the parser"),
                applied(3, "in-1"),
                applied(4, "in-2"),
                create(6, "b-7c", "parser race hypothesis\nrest"),
            ],
        );
        assert_eq!(
            main.line_views(),
            &[LineView {
                id: "b-7c".into(),
                parent: Some("main".into()),
                title: None,
                purpose: "parser race hypothesis".into(),
                state: LineState::Waiting,
                running: None,
                branch_point: Some(5),
                cut: Some(LineCut {
                    sequence: 5,
                    messages: 2,
                }),
            }]
        );
        let rows = main.snapshot().rows;
        assert_eq!(
            rows.iter().map(|row| row.cut).collect::<Vec<_>>(),
            [Some(0), Some(1), None],
            "a message cuts just before itself"
        );
        assert_eq!(rows[2].text, "parser race hypothesis · b-7c");
        let mut picked = Projection::default();
        apply(
            &mut picked,
            &[
                said(1, "in-3", "find the leak"),
                said(2, "in-4", "try the parser"),
                applied(3, "in-3"),
                applied(4, "in-4"),
                line_event(
                    5,
                    "create",
                    serde_json::json!({
                        "at": {"kind": "sequence", "sequence": 1},
                        "source": {"kind": "host", "operation_id": "op-0"},
                        "branch": "70560552-954d-4dd2",
                        "prompt": "try the cache",
                    }),
                ),
            ],
        );
        assert_eq!(
            picked.snapshot().rows[2].text,
            "try the cache · before “try the parser” · 70560552",
            "a line cut before a message names it, wherever its marker lands"
        );
        assert_eq!(
            rows[2].line.as_deref(),
            Some("b-7c"),
            "the marker enters the line it opened"
        );
        apply(
            &mut main,
            &[line_event(
                8,
                "ended",
                serde_json::json!({
                    "branch": "b-7c",
                    "endEvent": 6,
                    "source": {"kind": "tool", "turn_id": "t1", "request_id": "r1", "call_id": "c2"},
                }),
            )],
        );
        assert_eq!(main.line_views()[0].state, LineState::EndedItself);
        apply(&mut main, &[create(9, "b-91", "review")]);
        apply(
            &mut main,
            &[line_event(
                12,
                "ended",
                serde_json::json!({
                    "branch": "b-91",
                    "endEvent": 11,
                    "source": {"kind": "host", "operation_id": "op-1"},
                }),
            )],
        );
        assert_eq!(main.line_views()[1].state, LineState::EndedByOperation);
        main.apply(
            "b-7c",
            &serde_json::from_value(said(10, "in-5", "check it")).unwrap(),
        );
        let nested: Event =
            serde_json::from_value(create(13, "b-90", "review the change")).unwrap();
        main.apply("b-7c", &nested);
        assert_eq!(
            main.line_views().last(),
            Some(&LineView {
                id: "b-90".into(),
                parent: Some("b-7c".into()),
                title: None,
                purpose: "review the change".into(),
                state: LineState::Waiting,
                running: None,
                branch_point: Some(12),
                cut: Some(LineCut {
                    sequence: 12,
                    messages: 3,
                }),
            }),
            "a line a line opened is still a line of the Session"
        );
        let nested_end: Event = serde_json::from_value(line_event(
            14,
            "ended",
            serde_json::json!({
                "branch": "b-90",
                "endEvent": 13,
                "source": {"kind": "host", "operation_id": "op-2"},
            }),
        ))
        .unwrap();
        main.apply("b-7c", &nested_end);
        assert_eq!(
            main.line_views().last().map(|line| &line.state),
            Some(&LineState::EndedByOperation)
        );
        let cascaded: Event = serde_json::from_value(line_event(
            15,
            "ended",
            serde_json::json!({
                "branch": "b-90",
                "endEvent": 14,
                "source": {"kind": "tool", "turn_id": "t1", "request_id": "r1", "call_id": "c1"},
                "ancestor": "b-7c",
            }),
        ))
        .unwrap();
        main.apply("b-7c", &cascaded);
        assert_eq!(
            main.line_views().last().map(|line| &line.state),
            Some(&LineState::EndedWith("b-7c".into())),
            "a tool source does not make a cascade an end of its own"
        );
        let mut done = Projection::for_branch("b-90");
        let end: Event = serde_json::from_value(line_event(
            16,
            "end",
            serde_json::json!({
                "source": {"kind": "tool", "turn_id": "t1", "request_id": "r1", "call_id": "c1"},
                "ancestor": "b-7c",
            }),
        ))
        .unwrap();
        done.apply("b-90", &end);
        assert!(
            done.snapshot()
                .rows
                .iter()
                .any(|row| row.text == "This line ended (with b-7c)"),
            "a cascaded line's own transcript names its ancestor"
        );
    }

    #[test]
    fn image_messages_remain_visible_in_history_queue_and_transcript() {
        let image = serde_json::json!({
            "type": "image",
            "source": {"type": "url", "mediaType": "image/png", "url": "https://invalid.example/image.png"},
        });
        let input = |sequence, id, content| {
            serde_json::json!({
                "id": id, "sequence": sequence, "create_at": sequence,
                "type": "input", "name": "message",
                "data": {"user": {"content": content}, "mode": "queue"},
            })
        };
        let history = input(1, "history-image", serde_json::json!([image]));
        let mixed = input(
            4,
            "mixed-images",
            serde_json::json!([
                {"type": "text", "text": "Compare"}, image,
                {"type": "text", "text": "with"}, image,
            ]),
        );
        let applied = serde_json::json!({
            "id": "applied", "sequence": 5, "create_at": 5,
            "type": "input", "name": "applied", "data": {"input_id": "mixed-images"},
        });
        let history_applied = serde_json::json!({
            "id": "history-applied", "sequence": 2, "create_at": 2,
            "type": "input", "name": "applied", "data": {"input_id": "history-image"},
        });
        let history_consumed = serde_json::json!({
            "id": "history-consumed", "sequence": 3, "create_at": 3,
            "type": "input", "name": "consumed", "data": {"input_id": "history-image"},
        });
        let mut live = Projection::default();
        apply(
            &mut live,
            &[
                history.clone(),
                history_applied.clone(),
                history_consumed.clone(),
            ],
        );
        assert!(live.snapshot().rows[0].text.is_empty());
        assert_eq!(
            live.snapshot().rows[0].display.as_deref(),
            Some("[Image #1]")
        );
        live.set_running(true);
        apply(&mut live, std::slice::from_ref(&mixed));
        let expected = "Compare\n[Image #1]\nwith\n[Image #2]";
        assert_eq!(live.snapshot().queued[0].text, "Compare\nwith");
        assert_eq!(live.snapshot().queued[0].display.as_deref(), Some(expected));
        assert_eq!(
            serde_json::to_value(live.held_input("mixed-images").unwrap().1).unwrap(),
            mixed["data"]["user"],
            "display markers preserve the original queued image blocks"
        );
        apply(&mut live, std::slice::from_ref(&applied));
        assert!(!live.snapshot().queued[0].held);
        assert_eq!(live.snapshot().rows[1].text, "Compare\nwith");
        assert_eq!(live.snapshot().rows[1].display.as_deref(), Some(expected));
        let previous = crate::ui::i18n::active();
        crate::ui::i18n::set(crate::ui::i18n::Locale::ZhCn);
        let mut replay = Projection::default();
        apply(
            &mut replay,
            &[history, history_applied, history_consumed, mixed, applied],
        );
        assert!(replay.snapshot().rows[0].text.is_empty());
        assert_eq!(
            replay.snapshot().rows[0].display.as_deref(),
            Some("[Image #1]")
        );
        assert_eq!(replay.snapshot().rows[1].text, "Compare\nwith");
        assert_eq!(replay.snapshot().rows[1].display.as_deref(), Some(expected));
        crate::ui::i18n::set(previous);
    }

    #[test]
    fn loaded_skills_do_not_change_the_visible_message() {
        let previous = crate::ui::i18n::active();
        crate::ui::i18n::set(crate::ui::i18n::Locale::En);
        let image = serde_json::json!({
            "type": "image",
            "source": {"type": "url", "mediaType": "image/png", "url": "https://invalid.example/image.png"},
        });
        let block = |name: &str| {
            serde_json::json!({
                "type": "text",
                "text": format!(
                    "<dim-skill name=\"{name}\">\nSkill: {name}\nDescription: D\nFile: /tmp/{name}/SKILL.md\n\nInstructions:\nBODY-{name}\n</dim-skill>"
                ),
            })
        };
        let input = |sequence: u64, id: &str, content: serde_json::Value| {
            serde_json::json!({
                "id": id, "sequence": sequence, "create_at": sequence,
                "type": "input", "name": "message",
                "data": {"user": {"content": content}, "mode": "queue"},
            })
        };
        let applied = |sequence: u64, id: &str| {
            serde_json::json!({
                "id": format!("applied-{id}"), "sequence": sequence, "create_at": sequence,
                "type": "input", "name": "applied", "data": {"input_id": id},
            })
        };
        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[
                input(
                    1,
                    "one",
                    serde_json::json!([
                        {"type": "text", "text": "one $skill: checkin please"},
                        block("checkin"),
                    ]),
                ),
                applied(2, "one"),
                input(
                    3,
                    "two",
                    serde_json::json!([
                        {"type": "text", "text": "two"},
                        block("alpha"),
                        block("beta"),
                    ]),
                ),
                applied(4, "two"),
                input(
                    5,
                    "typed",
                    serde_json::json!([
                        {"type": "text", "text": "<dim-skill name=\"mine\">as typed"},
                    ]),
                ),
                applied(6, "typed"),
                input(
                    7,
                    "images",
                    serde_json::json!([
                        {"type": "text", "text": "look"},
                        image,
                        block("checkin"),
                    ]),
                ),
                applied(8, "images"),
            ],
        );
        let rows = projection.snapshot().rows;
        assert_eq!(rows[0].text, "one $skill: checkin please");
        assert_eq!(rows[0].display, None);
        assert_eq!(rows[1].text, "two");
        assert_eq!(rows[1].display, None);
        assert_eq!(
            rows[2].text, "<dim-skill name=\"mine\">as typed",
            "a first block is the operator's own text, shown as typed"
        );
        assert_eq!(rows[2].display, None);
        assert_eq!(rows[3].text, "look");
        assert_eq!(rows[3].display.as_deref(), Some("look\n[Image #1]"));
        crate::ui::i18n::set(previous);
    }

    #[test]
    fn a_hooks_context_is_its_own_row_and_never_the_operators_words() {
        let hook = "<dim-hooks kind=\"prompt-submit\">\nread src/parser.rs\nif a &lt; b &amp;&amp; c &gt; d, keep it short\n</dim-hooks>";
        let input = serde_json::json!({
            "id": "hooked", "sequence": 9, "create_at": 1,
            "type": "input", "name": "message",
            "data": {"user": {"content": [
                {"type": "text", "text": "why does the parser stall?"},
                {"type": "text", "text": hook},
            ]}, "mode": "queue"},
        });
        let applied = serde_json::json!({
            "id": "hooked-applied", "sequence": 10, "create_at": 1,
            "type": "input", "name": "applied", "data": {"input_id": "hooked"},
        });
        let mut projection = Projection::default();
        apply(&mut projection, &[input]);

        let queued = projection.snapshot().queued;
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].text, "why does the parser stall?");
        assert_eq!(
            queued[0].display, None,
            "the hook's body is not part of the message's presentation"
        );
        assert!(
            queued[0].recallable,
            "a message a hook added context to can still go back to the draft"
        );

        apply(&mut projection, &[applied]);
        let rows = projection.snapshot().rows;
        assert_eq!(rows[0].kind, RowKind::UserMessage);
        assert_eq!(rows[0].text, "why does the parser stall?");
        assert_eq!(rows[1].kind, RowKind::HookContext);
        assert_eq!(
            rows[1].text, "read src/parser.rs\nif a < b && c > d, keep it short",
            "the row draws the hook's words, not their escaped form"
        );
        assert_eq!(
            rows.len(),
            2,
            "one hook block is one row, and the message is the other"
        );
    }

    #[test]
    fn only_a_follow_up_draws_a_hook_row() {
        let raw = |sequence: u64, text: &str| {
            serde_json::json!({
                "id": format!("raw-{sequence}"), "sequence": sequence, "create_at": 1,
                "type": "input", "name": "message",
                "data": {"blocks": [{"type": "raw", "text": text}], "mode": "queue"},
            })
        };
        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[
                raw(
                    1,
                    "<dim-hooks kind=\"follow-up\">\nrun the suite\nfix parser::tests\nif a &lt; b &gt; c &amp;&amp; d, keep the diff small\n</dim-hooks>",
                ),
                raw(
                    2,
                    "<dim-hooks kind=\"session-start\">\nthe project's conventions\n</dim-hooks>",
                ),
                raw(
                    3,
                    "<dim-hooks kind=\"post-tool\" call_id=\"c1\" tool=\"exec\">\nthe command failed\n</dim-hooks>",
                ),
                raw(
                    4,
                    "<dim-goal kind=\"continuation\" branch=\"main\">\nkeep going\n</dim-goal>",
                ),
            ],
        );
        let rows = projection.snapshot().rows;
        assert_eq!(
            rows.len(),
            1,
            "one row for four inputs: {:?}",
            rows.iter().map(|row| &row.text).collect::<Vec<_>>()
        );
        assert_eq!(rows[0].kind, RowKind::HookFollowUp);
        assert_eq!(
            rows[0].text,
            "run the suite\nfix parser::tests\nif a < b > c && d, keep the diff small",
            "the row draws the hook's words, not their escaped form"
        );
        assert!(
            !rows[0].kind.is_message(),
            "a follow-up is not a message: no pick, count or rail reads it"
        );
        assert_eq!(rows[0].cut, None, "it carries no cut");
    }

    #[test]
    fn a_follow_up_after_a_pending_message_is_its_own_settled_row() {
        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[
                serde_json::json!({
                    "id": "spoken", "sequence": 1, "create_at": 1,
                    "type": "input", "name": "message",
                    "data": {"user": {"content": [
                        {"type": "text", "text": "still there?"},
                        {"type": "text", "text": "<dim-hooks kind=\"prompt-submit\">\nread the briefing\n</dim-hooks>"},
                    ]}, "mode": "queue"},
                }),
                serde_json::json!({
                    "id": "spoken-applied", "sequence": 2, "create_at": 1,
                    "type": "input", "name": "applied",
                    "data": {"input_id": "spoken", "mode": "queue"},
                }),
                serde_json::json!({
                    "id": "follow-up", "sequence": 3, "create_at": 1,
                    "type": "input", "name": "message",
                    "data": {"blocks": [{"type": "raw", "text":
                        "<dim-hooks kind=\"follow-up\">\nrun the suite\n</dim-hooks>"}],
                        "mode": "queue"},
                }),
            ],
        );
        let rows = projection.snapshot().rows;
        let kinds: Vec<RowKind> = rows.iter().map(|row| row.kind).collect();
        assert_eq!(
            kinds,
            [
                RowKind::UserMessage,
                RowKind::HookContext,
                RowKind::HookFollowUp
            ],
            "the pending message, its hook context, then the later follow-up"
        );
        assert!(rows[0].pending, "the message is still unread");
        assert_eq!(
            rows[1].parent_row.as_deref(),
            Some(rows[0].row_id.as_str()),
            "a hook context belongs to its message's group"
        );
        assert_eq!(
            rows[2].parent_row, None,
            "a follow-up belongs to no message: it is a later input, so nothing \
             that settles that message settles it"
        );
        assert!(
            !rows[2].pending,
            "a follow-up has no pending state: a raw input cannot be withdrawn \
             from the queue UI, so its row never changes"
        );
    }

    #[test]
    fn an_operators_own_marker_is_their_words_and_two_blocks_stay_queued() {
        let input = |id: &str, sequence: u64, content: serde_json::Value| {
            serde_json::json!({
                "id": id, "sequence": sequence, "create_at": 1,
                "type": "input", "name": "message",
                "data": {"user": {"content": content}, "mode": "queue"},
            })
        };
        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[
                input(
                    "typed",
                    1,
                    serde_json::json!([{"type": "text", "text": "<dim-hooks kind=\"prompt-submit\">mine</dim-hooks>"}]),
                ),
                input(
                    "two",
                    2,
                    serde_json::json!([
                        {"type": "text", "text": "first paragraph"},
                        {"type": "text", "text": "second paragraph"},
                    ]),
                ),
            ],
        );
        let queued = projection.snapshot().queued;
        let typed = queued.iter().find(|input| input.id == "typed").unwrap();
        assert_eq!(
            typed.text,
            "<dim-hooks kind=\"prompt-submit\">mine</dim-hooks>"
        );
        assert!(typed.recallable);
        let two = queued.iter().find(|input| input.id == "two").unwrap();
        assert_eq!(two.text, "first paragraph\nsecond paragraph");
        assert!(
            !two.recallable,
            "two operator blocks are not what Shift+Left scrolls back"
        );
    }

    #[test]
    fn a_queued_message_cuts_at_its_submission_and_a_withdrawn_one_is_not_counted() {
        let input = |sequence: u64, id: &str, text: &str, mode: &str| {
            serde_json::json!({
                "id": id, "sequence": sequence, "create_at": sequence * 1000,
                "type": "input", "name": "message",
                "data": {"user": {"content": [{"type": "text", "text": text}]}, "mode": mode},
            })
        };
        let control = |sequence: u64, name: &str, id: &str| {
            serde_json::json!({
                "id": format!("ev-{sequence}"), "sequence": sequence, "create_at": sequence * 1000,
                "type": "input", "name": name, "data": {"input_id": id},
            })
        };
        let mut main = Projection::default();
        apply(&mut main, &[input(1, "in-1", "find the leak", "queue")]);
        main.set_running(true);
        apply(
            &mut main,
            &[
                input(2, "in-2", "withdrawn", "queue"),
                control(3, "deleted", "in-2"),
                input(4, "in-4", "later", "queue"),
                control(6, "applied", "in-4"),
            ],
        );
        let rows = main.snapshot().rows;
        let later = rows.iter().find(|row| row.text == "later").unwrap();
        assert_eq!(
            later.cut,
            Some(3),
            "a message that waited in the queue cuts before its submission"
        );
        apply(
            &mut main,
            &[line_event(
                7,
                "create",
                serde_json::json!({
                    "at": {"kind": "sequence", "sequence": 3},
                    "source": {"kind": "host", "operation_id": "op-1"},
                    "branch": "b-1",
                    "prompt": "retry",
                }),
            )],
        );
        assert_eq!(
            main.line_views()[0].cut.map(|cut| cut.messages),
            Some(1),
            "a withdrawn message is not counted"
        );
    }

    #[test]
    fn a_user_message_stays_pending_until_it_is_consumed() {
        let input = |sequence: u64, id: &str, text: &str, mode: &str| {
            serde_json::json!({
                "id": id, "sequence": sequence, "create_at": sequence * 1000,
                "type": "input", "name": "message",
                "data": {"user": {"content": [{"type": "text", "text": text}]}, "mode": mode},
            })
        };
        let control = |sequence: u64, name: &str, id: &str| {
            serde_json::json!({
                "id": format!("ev-{sequence}"), "sequence": sequence, "create_at": sequence * 1000,
                "type": "input", "name": name, "data": {"input_id": id},
            })
        };
        let mut main = Projection::default();
        apply(&mut main, &[input(1, "in-1", "find the leak", "queue")]);
        assert!(
            main.snapshot().rows.is_empty(),
            "a message enters the transcript when the queue applies it"
        );
        assert!(main.snapshot().queued[0].held);
        apply(&mut main, &[control(2, "applied", "in-1")]);
        let rows = main.snapshot().rows;
        assert!(
            rows[0].pending,
            "a message applied but not consumed is pending"
        );
        apply(&mut main, &[control(3, "consumed", "in-1")]);
        assert!(
            !main.snapshot().rows[0].pending,
            "a consumed message settles out of pending"
        );
        main.set_running(true);
        apply(&mut main, &[input(4, "in-2", "and the test", "queue")]);
        assert_eq!(
            main.snapshot().queued.len(),
            1,
            "a message queued while a turn runs waits in the queue strip"
        );
        assert_eq!(
            main.snapshot().rows.len(),
            1,
            "a message without its input/applied is not in the transcript"
        );
        apply(&mut main, &[control(5, "applied", "in-2")]);
        let rows = main.snapshot().rows;
        assert_eq!(rows[1].text, "and the test");
        assert!(
            rows[1].pending,
            "a message applied but not consumed is pending"
        );
        assert!(!main.snapshot().queued[0].held);
        apply(
            &mut main,
            &[serde_json::json!({
                "id": "end-6", "sequence": 6, "create_at": 6000,
                "type": "turn", "name": "end",
                "data": {"turn_id": "t1", "status": "cancelled", "reason": "user stop"},
            })],
        );
        let rows = main.snapshot().rows;
        assert_eq!(rows.last().map(|row| row.text.as_str()), Some("stopped"));
        assert!(
            rows.iter()
                .any(|row| row.text == "and the test" && row.pending),
            "a stop leaves the applied message pending"
        );
        apply(&mut main, &[control(7, "consumed", "in-2")]);
        assert!(
            !main.snapshot().rows[1].pending,
            "a consumed message settles out of pending"
        );
        apply(
            &mut main,
            &[
                input(8, "in-3", "withdrawn", "queue"),
                control(9, "deleted", "in-3"),
            ],
        );
        assert!(
            main.snapshot()
                .rows
                .iter()
                .all(|row| row.text != "withdrawn"),
            "a withdrawn message never becomes a row"
        );
        let mut replay = Projection::default();
        apply(
            &mut replay,
            &[
                input(1, "in-5", "withdrawn", "queue"),
                control(2, "deleted", "in-5"),
                input(3, "in-6", "sent later", "queue"),
                input(4, "in-7", "change course", "steer"),
            ],
        );
        assert!(
            replay.snapshot().rows.is_empty(),
            "replay draws nothing before its input/applied"
        );
        assert_eq!(replay.snapshot().queued[0].id, "in-6");
        assert!(replay.snapshot().queued[0].held);
        assert_eq!(replay.snapshot().queued.len(), 1);
        assert!(replay.held_input("in-7").is_none());
        apply(&mut replay, &[control(5, "applied", "in-7")]);
        assert_eq!(replay.snapshot().rows[0].text, "change course");
    }

    #[test]
    fn snapshots_preserve_prior_output_while_streaming_continues() {
        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[step(1, "thinking", "plan"), step(2, "text", "Hel")],
        );
        let before = projection.snapshot().rows;
        apply(&mut projection, &[step(3, "text", "lo")]);
        let after = projection.snapshot().rows;
        assert_eq!(
            (before[1].text.as_str(), after[1].text.as_str()),
            ("Hel", "Hello")
        );
    }

    #[test]
    fn a_shell_run_the_app_server_recorded_is_a_shell_row() {
        let marker = "<dim-shell-input kind=\"command\" status=\"completed\" exit=\"0\" truncated=\"false\">\n$ ls\na\n\n</dim-shell-input>";
        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[
                serde_json::json!({ "id": "in-1", "sequence": 1, "create_at": 1000, "type": "input", "name": "message",
                    "data": { "blocks": [{ "type": "raw", "text": marker }], "mode": "append" } }),
                serde_json::json!({ "id": "in-2", "sequence": 2, "create_at": 2000, "type": "input", "name": "message",
                    "data": { "blocks": [{ "type": "raw", "text": "<other>context</other>" }] } }),
            ],
        );
        let rows = projection.snapshot().rows;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].kind, RowKind::Shell);
        assert_eq!(rows[0].text, marker);
    }

    #[test]
    fn a_compaction_row_runs_until_its_result_shows_what_replaced_the_context() {
        let mut projection = Projection::default();
        apply(&mut projection, &[compaction_start(3)]);
        let rows = projection.snapshot().rows;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, RowKind::Compaction);
        assert_eq!(
            rows[0].compaction,
            Some(CompactionView {
                detail: None,
                state: CompactionState::Running,
                text: String::new().into(),
                missing_sections: Vec::new(),
                insufficient: Vec::new(),
            })
        );
        let mut lazy = Projection::default();
        apply(
            &mut lazy,
            &[
                compaction_start(3),
                serde_json::json!({"id":"event-4","sequence":4,"create_at":4,
                "type":"display","name":"compaction","data":{"start":3,"strategy":"summary"}}),
            ],
        );
        let rows = lazy.snapshot().rows;
        assert_eq!(rows.len(), 1, "the summary settles the same running row");
        let view = rows[0].compaction.as_ref().unwrap();
        assert_eq!(view.state, CompactionState::Completed);
        assert!(view.text.is_empty(), "the body has not been requested");
        assert_eq!(
            view.detail,
            Some(CompactionDetail {
                event_id: "event-4".into(),
                state: CompactionDetailState::Unloaded,
                sequence: 4
            })
        );

        apply(
            &mut projection,
            &[compaction(
                4,
                Some(3),
                serde_json::json!({
                    "status": "completed",
                    "retain_from": "event-7",
                    "strategy": "summary",
                    "replacement": [{"role": "user", "content": "<dim-summary>\nThe parser is half done.\n</dim-summary>"}],
                    "diagnostics": diagnostics(),
                }),
            )],
        );
        let rows = projection.snapshot().rows;
        assert_eq!(rows.len(), 1, "the result settles the row its start opened");
        assert_eq!(
            rows[0].compaction,
            Some(CompactionView {
                detail: None,
                state: CompactionState::Completed,
                text: "<dim-summary>\nThe parser is half done.\n</dim-summary>".into(),
                missing_sections: Vec::new(),
                insufficient: Vec::new(),
            })
        );
    }

    #[test]
    fn compaction_rows_distinguish_fallback_from_unfamiliar_and_legacy_strategies() {
        for (strategy, state) in [
            ("fallback", CompactionState::Fallback),
            ("summary", CompactionState::Completed),
            ("future", CompactionState::Completed),
        ] {
            let mut projection = Projection::default();
            apply(
                &mut projection,
                &[
                    compaction(
                        2,
                        None,
                        serde_json::json!({
                            "status":"completed", "retain_from":"event-1", "strategy":strategy,
                            "replacement":[], "diagnostics":diagnostics(),
                        }),
                    ),
                    serde_json::json!({"id":"event-3","sequence":3,"create_at":3,
                    "type":"display","name":"compaction","data":{"strategy":strategy}}),
                ],
            );
            let rows = projection.snapshot().rows;
            assert_eq!(rows.len(), 2);
            for row in rows.iter() {
                assert_eq!(row.compaction.as_ref().unwrap().state, state);
            }
        }
    }

    #[test]
    fn a_completed_record_projects_only_its_strategy_messages() {
        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[
                compaction(
                    2,
                    None,
                    serde_json::json!({
                        "status": "completed",
                        "retain_from": "event-7",
                        "strategy": "summary",
                        "replacement": [
                            {"role": "user", "content": "<dim-summary>\nThe parser is half done.\n</dim-summary>"},
                            {"role": "user", "content": "<dim-digest>\nwrote src/cache.rs\nran exit 0: cargo test -p cache\n</dim-digest>"},
                            {"role": "user", "content": "Try the RwLock before touching the parser."},
                        ],
                        "replacement_parts": {"strategy": 1, "digest": 1},
                        "diagnostics": diagnostics(),
                    }),
                ),
                compaction(
                    3,
                    None,
                    serde_json::json!({
                        "status": "completed",
                        "retain_from": "event-7",
                        "strategy": "summary",
                        "replacement": [
                            {"role": "user", "content": "<dim-summary>\nThe parser is half done.\n</dim-summary>"},
                            {"role": "user", "content": "Try the RwLock before touching the parser."},
                        ],
                        "replacement_parts": {"strategy": 1, "digest": 0},
                        "diagnostics": diagnostics(),
                    }),
                ),
            ],
        );
        let rows = projection.snapshot().rows;
        let summary = "<dim-summary>\nThe parser is half done.\n</dim-summary>";
        let summaries: Vec<&str> = rows
            .iter()
            .map(|row| {
                let compaction = row.compaction.as_ref().expect("a compaction row");
                assert_eq!(compaction.state, CompactionState::Completed);
                compaction.text.as_ref()
            })
            .collect();
        assert_eq!(summaries, [summary, summary]);
    }

    #[test]
    fn an_outcome_that_is_not_completed_carries_its_reason() {
        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[
                compaction_start(2),
                compaction(
                    3,
                    Some(2),
                    serde_json::json!({
                        "status": "skipped",
                        "reason": "nothing to cut",
                        "diagnostics": diagnostics(),
                    }),
                ),
                compaction_start(5),
                compaction(
                    6,
                    Some(5),
                    serde_json::json!({
                        "status": "failed",
                        "error": "the summarizer returned nothing",
                    }),
                ),
                compaction_start(8),
                compaction(
                    9,
                    Some(8),
                    serde_json::json!({
                        "status": "cancelled",
                        "reason": "the capability was reloading",
                    }),
                ),
            ],
        );
        let rows = projection.snapshot().rows;
        let states: Vec<(CompactionState, &str)> = rows
            .iter()
            .map(|row| {
                let compaction = row.compaction.as_ref().expect("a compaction row");
                (compaction.state, compaction.text.as_ref())
            })
            .collect();
        assert_eq!(
            states,
            [
                (CompactionState::Skipped, "nothing to cut"),
                (CompactionState::Failed, "the summarizer returned nothing"),
                (CompactionState::Cancelled, "the capability was reloading"),
            ]
        );
    }

    #[test]
    fn a_result_no_start_opened_still_gets_its_row() {
        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[compaction(
                4,
                None,
                serde_json::json!({
                    "status": "failed",
                    "error": "context is not configured",
                }),
            )],
        );
        let rows = projection.snapshot().rows;
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].compaction,
            Some(CompactionView {
                detail: None,
                state: CompactionState::Failed,
                text: "context is not configured".into(),
                missing_sections: Vec::new(),
                insufficient: Vec::new(),
            })
        );
    }

    fn model_end(sequence: u64, data: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "sequence": sequence,
            "create_at": sequence * 1000,
            "type": "step",
            "name": "model-output-end",
            "data": data,
        })
    }

    fn failure_data(extra: serde_json::Value) -> serde_json::Value {
        let mut data = serde_json::json!({
            "turn_id": "t1",
            "request_id": "r1",
            "status": "failed",
            "error": "fixture error",
        });
        for (key, value) in extra.as_object().unwrap() {
            data[key] = value.clone();
        }
        data
    }

    fn failure_fact() -> serde_json::Value {
        serde_json::json!({
            "kind": "server_error",
            "status": 503,
            "providerCode": "overloaded",
            "requestId": "req-provider",
            "reason": "The server is overloaded",
            "cause": ["upstream 503"],
            "attempts": 3,
            "waitedMs": 4200,
        })
    }

    #[test]
    fn a_failure_fact_is_one_line_with_its_details_and_no_prefix() {
        use dim_agent_types::ModelFailureKind;
        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[model_end(
                1,
                failure_data(serde_json::json!({"failure": failure_fact()})),
            )],
        );
        let rows = projection.snapshot().rows;
        let row = rows
            .iter()
            .find(|row| row.kind == RowKind::Error)
            .expect("a failure row");
        assert_eq!(
            row.text,
            "The provider reported a server error: The server is overloaded. Try again later or choose another model. Tried 3 times over 4 s."
        );
        let details = row.failure.as_ref().expect("details");
        assert_eq!(details.kind, ModelFailureKind::ServerError);
        assert_eq!(details.status, Some(503));
        assert_eq!(details.provider_code.as_deref(), Some("overloaded"));
        assert_eq!(details.request_id.as_deref(), Some("req-provider"));
        assert_eq!((details.attempts, details.waited_ms), (3, 4200));
        assert_eq!(details.cause, ["upstream 503"]);
    }

    #[test]
    fn a_presentation_still_wins_over_the_failure_line() {
        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[model_end(
                1,
                failure_data(serde_json::json!({
                    "failure": failure_fact(),
                    "presentation": {
                        "source": "fixture_provider",
                        "reason": "unknown_error",
                        "serverMessage": "provider words",
                        "action": "Try later.",
                    },
                })),
            )],
        );
        let rows = projection.snapshot().rows;
        let row = rows.iter().find(|row| row.kind == RowKind::Error).unwrap();
        assert_eq!(row.text, "model failed: provider words. Try later.");
        assert!(row.failure.is_none());
    }

    #[test]
    fn dim_relay_plan_recovery_renders_full_targets_at_narrow_width() {
        use crate::ui::render::markdown::MarkdownRenderer;
        use crate::ui::theme::{Appearance, ColorMode, Theme};
        use crate::ui::transcript::{block::project_row, blocks::render_block, tool_group::Detail};

        let issuer = "https://accounts.enterprise.example.test";
        let theme = Theme::system(ColorMode::TrueColor, Appearance::Dark, None);
        let markdown = MarkdownRenderer::new(&theme);
        let subscription = format!("{issuer}/console/subscription");
        let pricing = format!("{issuer}/console/pricing");
        for (reason, labels, urls, usage_hint) in [
            (
                "quota_exhausted",
                &["Buy top-up pack", "Upgrade plan"][..],
                vec![&subscription, &pricing],
                false,
            ),
            (
                "subscription_expired",
                &["Renew current plan", "Choose another plan"][..],
                vec![&subscription, &pricing],
                false,
            ),
            (
                "no_subscription",
                &["Subscribe to a plan"][..],
                vec![&pricing],
                false,
            ),
            (
                "feature_not_entitled",
                &["Renew / upgrade"][..],
                vec![&pricing],
                true,
            ),
        ] {
            let mut projection = Projection::default();
            apply(
                &mut projection,
                &[model_end(
                    1,
                    failure_data(serde_json::json!({
                        "failure": failure_fact(),
                        "presentation": {"source": "dim_oauth_relay", "reason": reason, "action": "view_plan"},
                    })),
                )],
            );
            let rows = projection.snapshot().rows;
            let index = rows
                .iter()
                .position(|row| row.kind == RowKind::Error)
                .unwrap();
            let block = project_row(&rows, index, Detail::Collapsed, Some(issuer));
            for fullscreen in [false, true] {
                let rendered = render_block(&block, 38, &theme.palette, &markdown, fullscreen);
                let shown = rendered.join("\n");
                assert_eq!(shown.contains("/usage"), usage_hint, "{shown}");
                assert!(
                    !shown.contains("view_plan") && !shown.contains("upstream 503"),
                    "{shown}"
                );
                let mut offset = 0;
                for (&label, url) in labels.iter().zip(&urls) {
                    let after_label =
                        shown[offset..].find(label).expect(label) + offset + label.len();
                    let target = format!("\x1b]8;;{url}\x1b\\");
                    let first = shown[after_label..].find(&target).expect(url) + after_label;
                    assert!(
                        shown[after_label..first].contains('\n'),
                        "URL starts on the label row"
                    );
                    assert_eq!(
                        shown.matches(&target).count(),
                        2,
                        "both wrapped rows must open the full URL"
                    );
                    offset = first + target.len();
                }
                let targets = shown.matches("\x1b]8;;https://").count();
                assert_eq!(
                    targets,
                    urls.len() * 2,
                    "unexpected recovery entry: {shown}"
                );
            }
        }
    }

    #[test]
    fn an_old_event_shows_the_error_with_its_prefix() {
        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[model_end(1, failure_data(serde_json::json!({})))],
        );
        let rows = projection.snapshot().rows;
        let row = rows.iter().find(|row| row.kind == RowKind::Error).unwrap();
        assert_eq!(row.text, "model failed: fixture error");
    }

    #[test]
    fn a_failure_after_output_starts_with_the_incomplete_sentence() {
        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[
                step(1, "text", "half an answer"),
                model_end(
                    2,
                    failure_data(serde_json::json!({"failure": failure_fact()})),
                ),
            ],
        );
        let rows = projection.snapshot().rows;
        let row = rows.iter().find(|row| row.kind == RowKind::Error).unwrap();
        assert!(
            row.text
                .starts_with("The response above is incomplete. The provider reported"),
            "{}",
            row.text
        );
    }

    #[test]
    fn a_full_window_keeps_the_new_answer_or_warning_across_pages() {
        for success in [false, true] {
            let mut earlier = Projection::default();
            let failure = serde_json::json!({
                "kind": "output_limit", "providerCode": "model_context_window_exceeded",
                "attempts": 1, "waitedMs": 0,
            });
            apply(
                &mut earlier,
                &[
                    model_start(1),
                    step(2, "text", "draft"),
                    model_end(
                        3,
                        failure_data(serde_json::json!({
                            "failure":failure,
                            "budget":{"inputTokens":30000.0,"contextWindow":32000.0,
                            "requestedMaxTokens":8000.0,"allowedMaxTokens":0.0,"ratio":1.0}
                        })),
                    ),
                    compaction_start(4),
                ],
            );
            let mut page = Projection::default();
            let outcome = if success {
                serde_json::json!({"status":"completed","strategy":"summary","retain_from":"old",
                    "replacement":[{"role":"user","content":"summary"}],
                    "diagnostics":diagnostics()})
            } else {
                serde_json::json!({"status":"failed","error":"offline"})
            };
            apply(
                &mut page,
                &[compaction(5, Some(4), outcome), model_start_req(6, "retry")],
            );
            if success {
                let mut answer = step(7, "text", "DO NOT DEPLOY");
                answer["data"]["request_id"] = "retry".into();
                apply(
                    &mut page,
                    &[
                        answer,
                        model_end(
                            8,
                            serde_json::json!({
                                "turn_id":"t1","request_id":"retry",
                                "status":"completed","finish_reason":"end_turn"
                            }),
                        ),
                    ],
                );
            } else {
                apply(
                    &mut page,
                    &[model_end(
                        7,
                        failure_data(serde_json::json!({"request_id":"retry","failure":failure})),
                    )],
                );
            }
            page.prepend(earlier);
            let rows = page.snapshot().rows;
            let answer = rows
                .iter()
                .rev()
                .find(|row| row.kind == RowKind::AssistantMessage)
                .unwrap();
            assert_eq!(answer.text, if success { "DO NOT DEPLOY" } else { "draft" });
            let warning =
                "The context window is full. Compact the conversation or start a new session.";
            assert_eq!(
                rows.iter().filter(|row| row.text.contains(warning)).count(),
                usize::from(!success)
            );
        }
    }

    #[test]
    fn a_full_window_suggests_compaction_after_partial_output() {
        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[
                step(1, "text", "half an answer"),
                model_end(
                    2,
                    failure_data(serde_json::json!({"failure": {
                        "kind": "output_limit",
                        "providerCode": "model_context_window_exceeded",
                        "attempts": 1,
                        "waitedMs": 0,
                    }})),
                ),
            ],
        );
        let rows = projection.snapshot().rows;
        let row = rows.iter().find(|row| row.kind == RowKind::Error).unwrap();
        assert_eq!(
            row.text,
            "The response above is incomplete. The context window is full. Compact the conversation or start a new session."
        );
    }

    #[test]
    fn a_single_attempt_has_no_tried_suffix() {
        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[model_end(
                1,
                failure_data(serde_json::json!({"failure": {
                    "kind": "server_error",
                    "reason": "The server is overloaded",
                    "attempts": 1,
                    "waitedMs": 0,
                }})),
            )],
        );
        let rows = projection.snapshot().rows;
        let row = rows.iter().find(|row| row.kind == RowKind::Error).unwrap();
        assert_eq!(
            row.text,
            "The provider reported a server error: The server is overloaded. Try again later or choose another model."
        );
    }

    #[test]
    fn a_tool_row_alone_starts_the_incomplete_sentence() {
        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[
                serde_json::json!({
                    "sequence": 1, "create_at": 1000, "type": "step", "name": "tool-use",
                    "data": {
                        "turn_id": "t1", "request_id": "r1",
                        "call": {"id": "c1", "name": "read", "input": {}},
                    },
                }),
                model_end(
                    2,
                    failure_data(serde_json::json!({"failure": failure_fact()})),
                ),
            ],
        );
        let rows = projection.snapshot().rows;
        let row = rows.iter().find(|row| row.kind == RowKind::Error).unwrap();
        assert!(
            row.text.starts_with("The response above is incomplete."),
            "{}",
            row.text
        );
    }

    #[test]
    fn the_turn_repeat_is_dropped_for_a_failure_without_presentation() {
        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[
                model_end(
                    1,
                    failure_data(serde_json::json!({"failure": failure_fact()})),
                ),
                serde_json::json!({
                    "sequence": 2, "create_at": 2000, "type": "turn", "name": "end",
                    "data": {"turn_id": "t1", "status": "failed", "error": "fixture error"},
                }),
            ],
        );
        let rows = projection.snapshot().rows;
        let errors: Vec<_> = rows
            .iter()
            .filter(|row| row.kind == RowKind::Error)
            .collect();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(
            errors[0]
                .text
                .starts_with("The provider reported a server error")
        );
    }

    #[test]
    fn a_rejected_request_that_will_be_recovered_draws_no_error() {
        let budget = serde_json::json!({
            "inputTokens": 34153.0, "contextWindow": 1000000.0,
            "requestedMaxTokens": 8000.0, "allowedMaxTokens": 0.0, "ratio": 1.0,
        });
        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[
                model_end(
                    1,
                    failure_data(serde_json::json!({
                        "failure": {"kind": "context_too_long",
                            "reason": "This model's maximum context length is 1000000 tokens",
                            "attempts": 1, "waitedMs": 0},
                        "budget": budget,
                    })),
                ),
                compaction_start(2),
                compaction(
                    3,
                    Some(2),
                    serde_json::json!({
                        "status": "completed", "retain_from": "dim-2", "strategy": "summary",
                        "replacement": [{"role": "user", "content": "<dim-summary>\nEarlier turns.\n</dim-summary>"}],
                        "diagnostics": diagnostics(),
                    }),
                ),
                model_end(
                    4,
                    serde_json::json!({"turn_id": "t1", "request_id": "r2",
                        "status": "completed", "finish_reason": "end_turn"}),
                ),
                serde_json::json!({
                    "sequence": 5, "create_at": 5000, "type": "turn", "name": "end",
                    "data": {"turn_id": "t1", "status": "completed", "reason": "end_turn"},
                }),
            ],
        );
        let rows = projection.snapshot().rows;
        assert!(
            rows.iter().all(|row| row.kind != RowKind::Error),
            "{rows:?}"
        );
    }

    #[test]
    fn the_final_failure_keeps_one_error_with_its_contributors() {
        let note = "Largest estimated parts: messages 34153 tokens, tools 5120 tokens";
        let reason = format!("This model's maximum context length is 1000000 tokens. {note}");
        let error = format!(
            "The conversation is longer than the model accepts: {reason}. Compact the conversation or start a new session."
        );
        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[
                model_end(
                    1,
                    failure_data(serde_json::json!({
                        "error": error,
                        "failure": {"kind": "context_too_long", "reason": reason,
                            "attempts": 1, "waitedMs": 0},
                    })),
                ),
                serde_json::json!({
                    "sequence": 2, "create_at": 2000, "type": "turn", "name": "end",
                    "data": {"turn_id": "t1", "status": "failed", "error": error},
                }),
            ],
        );
        let rows = projection.snapshot().rows;
        let errors: Vec<_> = rows
            .iter()
            .filter(|row| row.kind == RowKind::Error)
            .collect();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].text.contains(note), "{}", errors[0].text);
    }

    #[test]
    fn a_turn_failure_that_is_not_a_model_failure_still_prints() {
        let mut projection = Projection::default();
        apply(
            &mut projection,
            &[serde_json::json!({
                "sequence": 1, "create_at": 1000, "type": "turn", "name": "end",
                "data": {"turn_id": "t1", "status": "failed", "error": "context preparation failed"},
            })],
        );
        let rows = projection.snapshot().rows;
        let row = rows.iter().find(|row| row.kind == RowKind::Error).unwrap();
        assert_eq!(row.text, "turn failed: context preparation failed");
    }

    #[test]
    fn a_timed_out_killed_or_non_zero_exit_task_finishes_failed() {
        let started = |task: &str| {
            serde_json::json!({
                "id": format!("started-{task}"),
                "sequence": 1,
                "create_at": 1000,
                "type": "exec",
                "name": "started",
                "data": {
                    "turn_id": "turn", "request_id": "request",
                    "call_id": task, "task_id": task,
                    "description": "cargo build",
                    "output_path": "/server/private/output",
                },
            })
        };
        for (task, status, result, outcome) in [
            (
                "timed-out",
                "failed",
                serde_json::json!({"content": "Command timed out.", "isError": true}),
                TaskOutcome::Failed,
            ),
            (
                "killed",
                "failed",
                serde_json::json!({
                    "content": "Command terminated with SIGKILL.",
                    "isError": true,
                    "structuredContent": {"signal": "SIGKILL"},
                }),
                TaskOutcome::Failed,
            ),
            (
                "exit-seven",
                "failed",
                serde_json::json!({
                    "content": "Command failed with exit code 7.",
                    "isError": true,
                    "structuredContent": {"exitCode": 7},
                }),
                TaskOutcome::Failed,
            ),
            (
                "done",
                "completed",
                serde_json::json!({"content": "Command finished."}),
                TaskOutcome::Completed,
            ),
            (
                "stopped",
                "cancelled",
                serde_json::json!({
                    "content": "Command cancelled by user.",
                    "isError": true,
                    "structuredContent": {"signal": "SIGTERM"},
                }),
                TaskOutcome::Stopped,
            ),
        ] {
            let mut projection = Projection::default();
            apply(
                &mut projection,
                &[
                    started(task),
                    serde_json::json!({
                        "id": format!("ended-{task}"),
                        "sequence": 2,
                        "create_at": 2000,
                        "type": "exec",
                        "name": "ended",
                        "data": {"task_id": task, "status": status, "result": result},
                    }),
                ],
            );
            let snapshot = projection.snapshot();
            let finish = snapshot.tasks[0]
                .finished
                .as_ref()
                .expect("a finished task");
            assert_eq!(finish.outcome, outcome, "{task}: {finish:?}");
            assert_eq!(finish.at, 2000, "{task}: the end's own time");
            assert!(!finish.replayed, "{task}: the live stream carried the end");
        }
    }

    #[test]
    fn a_retry_progress_reaches_the_snapshot_and_clears() {
        let mut projection = Projection::default();
        let retrying: Progress = serde_json::from_value(serde_json::json!({
            "sessionId": "s", "branchId": "main", "requestId": "r1",
            "text": "", "textOffset": 0, "thinking": "", "thinkingOffset": 0,
            "retry": {
                "attempt": 3, "maxAttempts": 8, "retryAtMs": 1_700_000_000_000u64,
                "kind": "server_error", "reason": "The server is overloaded",
            },
        }))
        .unwrap();
        projection.progress(&retrying);
        let retry = projection.snapshot().retry.expect("a retry");
        assert_eq!((retry.attempt, retry.max_attempts), (3, 8));
        assert_eq!(retry.kind, dim_agent_types::ModelFailureKind::ServerError);
        assert_eq!(retry.reason.as_deref(), Some("The server is overloaded"));
        let done: Progress = serde_json::from_value(serde_json::json!({
            "sessionId": "s", "branchId": "main", "requestId": "r1",
            "text": "", "textOffset": 0, "thinking": "", "thinkingOffset": 0,
        }))
        .unwrap();
        projection.progress(&done);
        assert!(projection.snapshot().retry.is_none());
    }

    #[test]
    fn a_coalesced_clear_rebuilds_the_thought_row_from_the_new_attempt() {
        let mut projection = Projection::default();
        apply(&mut projection, &[model_start(1)]);
        projection.progress(&part_progress("failed attempt", "first", 1000));
        let first = projection.snapshot().rows[0].row_id.clone();
        projection.progress(&part_progress(
            "a longer successful thought",
            "second",
            5000,
        ));
        let rows = projection.snapshot().rows;
        assert_eq!(
            rows.len(),
            1,
            "the replaced attempt leaves one thought row: {rows:?}"
        );
        assert_ne!(
            rows[0].row_id, first,
            "the rebuilt thought row has a new identity"
        );
        assert_eq!(rows[0].text, "a longer successful thought");
        apply(
            &mut projection,
            &[
                step_with_id(5, "second", "thinking", "a longer successful thought"),
                step(6, "text", "Done."),
            ],
        );
        let rows = projection.snapshot().rows;
        assert_eq!(
            rows[0].elapsed_ms,
            Some(1000),
            "the span starts at the new attempt: {rows:?}"
        );
    }

    #[test]
    fn a_retry_without_thinking_leaves_no_empty_thought_row() {
        let mut projection = Projection::default();
        apply(&mut projection, &[model_start(1)]);
        projection.progress(&part_progress("failed attempt", "first", 1000));
        projection.progress(&empty_progress());
        apply(
            &mut projection,
            &[model_end(
                2,
                failure_data(serde_json::json!({"failure": failure_fact()})),
            )],
        );
        let rows = projection.snapshot().rows;
        assert!(
            !rows.iter().any(|row| row.kind == RowKind::Thinking),
            "the replaced thought leaves no empty row: {rows:?}"
        );
        let row = rows
            .iter()
            .find(|row| row.kind == RowKind::Error)
            .expect("a failure row");
        assert!(
            !row.text.starts_with("The response above is incomplete."),
            "nothing showed above the failure: {}",
            row.text
        );
    }

    #[test]
    fn a_coalesced_clear_before_text_leaves_no_empty_thought_row() {
        let mut projection = Projection::default();
        apply(&mut projection, &[model_start(1)]);
        projection.progress(&part_progress("failed attempt", "first", 1000));
        projection.progress(
            &serde_json::from_value(serde_json::json!({
                "sessionId": "s", "branchId": "main", "requestId": "r1",
                "text": "partial answer", "textOffset": 0, "textAfterSequence": 1,
                "thinking": "", "thinkingOffset": 0,
            }))
            .unwrap(),
        );
        apply(&mut projection, &[step(2, "text", "partial answer")]);
        let rows = projection.snapshot().rows;
        assert!(
            !rows.iter().any(|row| row.kind == RowKind::Thinking),
            "the replaced thought leaves no empty row: {rows:?}"
        );
        assert!(
            rows.iter().any(|row| row.text == "partial answer"),
            "the new attempt's text shows: {rows:?}"
        );
    }

    #[test]
    fn a_durable_thought_before_the_retry_notice_rebuilds_the_row() {
        let mut projection = Projection::default();
        apply(&mut projection, &[model_start(1)]);
        projection.progress(&part_progress("failed attempt", "first", 1000));
        let replaced = projection.snapshot().rows[0].row_id.clone();
        apply(
            &mut projection,
            &[step_with_id(
                5,
                "second",
                "thinking",
                "a longer successful thought",
            )],
        );
        let rows = projection.snapshot().rows;
        assert_eq!(
            rows.len(),
            1,
            "the replaced attempt leaves one thought row: {rows:?}"
        );
        assert_ne!(
            rows[0].row_id, replaced,
            "the rebuilt thought row has a new identity"
        );
        assert_eq!(rows[0].text, "a longer successful thought");
        apply(&mut projection, &[step(6, "text", "Done.")]);
        let rows = projection.snapshot().rows;
        assert_eq!(
            rows[0].elapsed_ms,
            Some(1000),
            "the span starts at the new attempt, not the replaced one: {rows:?}"
        );
    }

    #[test]
    fn a_durable_text_before_the_retry_notice_leaves_no_empty_thought_row() {
        let mut projection = Projection::default();
        apply(&mut projection, &[model_start(1)]);
        projection.progress(&part_progress("failed attempt", "first", 1000));
        apply(&mut projection, &[step(5, "text", "answer")]);
        let rows = projection.snapshot().rows;
        assert!(
            !rows.iter().any(|row| row.kind == RowKind::Thinking),
            "the replaced thought leaves no empty row: {rows:?}"
        );
        assert!(
            rows.iter().any(|row| row.text == "answer"),
            "the new attempt's text shows: {rows:?}"
        );
    }

    #[test]
    fn a_durable_tool_event_before_the_retry_notice_leaves_no_empty_thought_row() {
        let mut projection = Projection::default();
        apply(&mut projection, &[model_start(1)]);
        projection.progress(&part_progress("failed attempt", "first", 1000));
        apply(
            &mut projection,
            &[serde_json::json!({
                "id": "tool-start-1",
                "sequence": 5,
                "create_at": 5000,
                "type": "step",
                "name": "tool-use-start",
                "data": {"turn_id": "t1", "request_id": "r1", "call_id": "call", "name": "echo"},
            })],
        );
        let rows = projection.snapshot().rows;
        assert!(
            !rows.iter().any(|row| row.kind == RowKind::Thinking),
            "the replaced thought leaves no empty row: {rows:?}"
        );
        apply(
            &mut projection,
            &[model_end(
                6,
                failure_data(serde_json::json!({"failure": failure_fact()})),
            )],
        );
        let rows = projection.snapshot().rows;
        let row = rows
            .iter()
            .find(|row| row.kind == RowKind::Error)
            .expect("a failure row");
        assert!(
            !row.text.starts_with("The response above is incomplete."),
            "nothing showed above the failure: {}",
            row.text
        );

        let mut projection = Projection::default();
        apply(&mut projection, &[model_start(1)]);
        projection.progress(&part_progress("failed attempt", "first", 1000));
        apply(
            &mut projection,
            &[serde_json::json!({
                "id": "tool-1",
                "sequence": 5,
                "create_at": 5000,
                "type": "step",
                "name": "tool-use",
                "data": {"turn_id": "t1", "request_id": "r1",
                    "call": {"id": "call", "name": "echo", "input": {}}},
            })],
        );
        let rows = projection.snapshot().rows;
        assert!(
            !rows.iter().any(|row| row.kind == RowKind::Thinking),
            "the tool use drops the replaced row: {rows:?}"
        );
    }

    #[test]
    fn a_retry_terminal_takes_the_replaced_thought_without_an_empty_row() {
        let mut projection = Projection::default();
        apply(&mut projection, &[model_start(1)]);
        projection.progress(&part_progress("failed attempt", "first", 1000));
        let end = model_end(
            2,
            failure_data(serde_json::json!({
                "failure": {
                    "kind": "server_error",
                    "cause": [],
                    "attempts": 2,
                    "waitedMs": 0,
                    "retried": true,
                },
            })),
        );
        let decoded = serde_json::from_value::<Event>(end.clone());
        assert!(
            decoded.is_ok(),
            "the terminal fact carries its retry boundary: {} ({:?})",
            serde_json::to_string(&end).unwrap(),
            decoded.as_ref().err()
        );
        apply(&mut projection, &[end]);
        let rows = projection.snapshot().rows;
        assert!(
            !rows.iter().any(|row| row.kind == RowKind::Thinking),
            "the replaced thought leaves no empty row: {rows:?}"
        );
        let row = rows
            .iter()
            .find(|row| row.kind == RowKind::Error)
            .expect("a failure row");
        assert!(
            !row.text.starts_with("The response above is incomplete."),
            "nothing showed above the failure: {}",
            row.text
        );
    }

    #[test]
    fn a_retry_terminal_keeps_the_final_attempts_own_thought() {
        let mut projection = Projection::default();
        apply(&mut projection, &[model_start(1)]);
        projection.progress(&part_progress("failed attempt", "first", 1000));
        projection.progress(&part_progress("final thought", "second", 2000));
        let end = model_end(
            2,
            failure_data(serde_json::json!({
                "failure": {
                    "kind": "server_error",
                    "cause": [],
                    "attempts": 2,
                    "waitedMs": 0,
                    "retried": true,
                    "thinkingPartId": "second",
                },
            })),
        );
        let decoded = serde_json::from_value::<Event>(end.clone());
        assert!(
            decoded.is_ok(),
            "the terminal fact names the final attempt's block: {} ({:?})",
            serde_json::to_string(&end).unwrap(),
            decoded.as_ref().err()
        );
        apply(&mut projection, &[end]);
        let rows = projection.snapshot().rows;
        let thought = rows
            .iter()
            .find(|row| row.kind == RowKind::Thinking)
            .expect("the final attempt keeps its thought");
        assert!(!thought.streaming);
        assert_eq!(thought.text, "", "only progress showed it");
        let row = rows
            .iter()
            .find(|row| row.kind == RowKind::Error)
            .expect("a failure row");
        assert!(
            row.text.starts_with("The response above is incomplete."),
            "the final attempt showed a response above the failure: {}",
            row.text
        );
    }

    #[test]
    fn a_retry_terminal_takes_the_replaced_thought_when_a_steer_cancels_it() {
        let mut projection = Projection::default();
        apply(&mut projection, &[model_start(1)]);
        projection.progress(&part_progress("failed attempt", "first", 1000));
        apply(
            &mut projection,
            &[model_end(
                2,
                serde_json::json!({
                    "turn_id": "t1",
                    "request_id": "r1",
                    "status": "cancelled",
                    "reason": "replaced by steer",
                }),
            )],
        );
        let rows = projection.snapshot().rows;
        assert!(
            !rows.iter().any(|row| row.kind == RowKind::Thinking),
            "the replaced thought leaves no empty row: {rows:?}"
        );
    }

    fn text_step(sequence: u64, id: &str, request: &str, delta: &str) -> serde_json::Value {
        serde_json::json!({
            "id": id,
            "sequence": sequence,
            "create_at": sequence * 1000,
            "type": "step",
            "name": "text",
            "data": { "turn_id": "t1", "request_id": request, "delta": delta },
        })
    }

    fn thinking_step(sequence: u64, id: &str, request: &str, delta: &str) -> serde_json::Value {
        let mut step = text_step(sequence, id, request, delta);
        step["name"] = "thinking".into();
        step
    }

    fn output_end_req(sequence: u64, request: &str) -> serde_json::Value {
        serde_json::json!({
            "sequence": sequence,
            "create_at": sequence * 1000,
            "type": "step",
            "name": "model-output-end",
            "data": { "turn_id": "t1", "request_id": request, "status": "completed", "finish_reason": "end_turn" },
        })
    }

    fn turn_start_in(sequence: u64, turn: &str) -> serde_json::Value {
        serde_json::json!({
            "sequence": sequence,
            "create_at": sequence * 1000,
            "type": "turn",
            "name": "start",
            "data": { "turn_id": turn },
        })
    }

    fn turn_end_in(sequence: u64, turn: &str) -> serde_json::Value {
        serde_json::json!({
            "sequence": sequence,
            "create_at": sequence * 1000,
            "type": "turn",
            "name": "end",
            "data": { "turn_id": turn, "status": "completed", "reason": "end_turn" },
        })
    }

    fn model_start_in(sequence: u64, turn: &str, request: &str) -> serde_json::Value {
        serde_json::json!({
            "sequence": sequence,
            "create_at": sequence * 1000,
            "type": "step",
            "name": "model-start",
            "data": { "turn_id": turn, "request_id": request },
        })
    }

    fn text_in(
        sequence: u64,
        id: &str,
        turn: &str,
        request: &str,
        delta: &str,
    ) -> serde_json::Value {
        serde_json::json!({
            "id": id,
            "sequence": sequence,
            "create_at": sequence * 1000,
            "type": "step",
            "name": "text",
            "data": { "turn_id": turn, "request_id": request, "delta": delta },
        })
    }

    fn output_end_in(sequence: u64, turn: &str, request: &str) -> serde_json::Value {
        serde_json::json!({
            "sequence": sequence,
            "create_at": sequence * 1000,
            "type": "step",
            "name": "model-output-end",
            "data": { "turn_id": turn, "request_id": request, "status": "completed", "finish_reason": "end_turn" },
        })
    }

    fn ground_rows(events: &[serde_json::Value]) -> Vec<(RowKind, String, String, bool)> {
        let mut projection = Projection::default();
        apply(&mut projection, events);
        projection.whole_history("main");
        shapes(&projection)
    }

    fn assert_thoughts_in_whole_history(
        partial: &[(RowKind, String, String, bool)],
        whole: &[(RowKind, String, String, bool)],
        label: &str,
    ) {
        let thoughts: Vec<&str> = whole
            .iter()
            .filter(|(kind, ..)| *kind == RowKind::Thinking)
            .map(|(_, text, ..)| text.as_str())
            .collect();
        for (kind, text, row_id, _) in partial {
            if *kind != RowKind::Thinking {
                continue;
            }
            assert!(
                thoughts.contains(&text.as_str()),
                "{label}: the partial view drew Thinking {text:?} (row {row_id}) the whole history does not: partial {partial:?}, whole {whole:?}"
            );
        }
    }

    fn shapes(projection: &Projection) -> Vec<(RowKind, String, String, bool)> {
        projection
            .snapshot()
            .rows
            .iter()
            .map(|row| {
                (
                    row.kind,
                    row.text.clone(),
                    row.row_id.clone(),
                    row.streaming,
                )
            })
            .collect()
    }

    fn project_split(events: &[serde_json::Value], cuts: &[usize]) -> Projection {
        let mut pages: Vec<&[serde_json::Value]> = Vec::new();
        let mut start = 0;
        for cut in cuts {
            pages.push(&events[start..*cut]);
            start = *cut;
        }
        pages.push(&events[start..]);
        let mut merged = Projection::default();
        apply(&mut merged, pages[pages.len() - 1]);
        for page in pages[..pages.len() - 1].iter().rev() {
            let mut older = Projection::default();
            apply(&mut older, page);
            merged.prepend(older);
        }
        merged
    }

    fn differential_sequences() -> Vec<(&'static str, Vec<serde_json::Value>)> {
        vec![
            (
                "a tagged block the boundary cuts",
                vec![
                    step_with_id(2, "text-1", "text", "<thinking>x</thin"),
                    step_with_id(3, "text-1", "text", "king>answer1"),
                    output_end(4),
                ],
            ),
            (
                "several tagged blocks across two tool uses",
                vec![
                    step_with_id(2, "text-1", "text", "<thinking>a</thinking>answer1"),
                    tool_use(3, "c1"),
                    step_with_id(4, "text-2", "text", "<thinking>b</thin"),
                    step_with_id(5, "text-2", "text", "king>answer2"),
                    tool_use(6, "c2"),
                    step_with_id(7, "text-3", "text", "<thinking>c</thinking>answer3"),
                    output_end(8),
                ],
            ),
            (
                "back to back tool uses without text between them",
                vec![
                    step_with_id(2, "text-1", "text", "<thinking>x</thinking>answer1"),
                    tool_use(3, "c1"),
                    tool_use(4, "c2"),
                    step_with_id(5, "text-2", "text", "<thinking>y</thinking>answer2"),
                    output_end(6),
                ],
            ),
            (
                "two requests side by side",
                vec![
                    text_step(2, "r1-t1", "r1", "<thinking>a</thinking>answer1"),
                    output_end_req(3, "r1"),
                    text_step(4, "r2-t1", "r2", "<thinking>b</thinking>answer2"),
                    output_end_req(5, "r2"),
                ],
            ),
            (
                "thinking between the blocks",
                vec![
                    step_with_id(2, "text-1", "text", "<thinking>x</thinking>answer1"),
                    tool_use(3, "c1"),
                    thinking_step(4, "r1-th", "r1", "w0"),
                    step_with_id(5, "text-2", "text", "<thinking>y</thinking>answer2"),
                    output_end(6),
                ],
            ),
            (
                "a boundary ahead of a literal tag mention",
                vec![
                    step_with_id(2, "text-1", "text", "plain lead "),
                    step_with_id(3, "text-1", "text", "<thinking>quoted</thinking> rest"),
                    output_end(4),
                ],
            ),
            (
                "an open token the boundary splits",
                vec![
                    step_with_id(2, "text-1", "text", "<thin"),
                    step_with_id(3, "text-1", "text", "king>inner</thinking>answer"),
                    output_end(4),
                ],
            ),
            (
                "a boundary inside the close tag",
                vec![
                    step_with_id(2, "text-1", "text", "<thinking>x</th"),
                    step_with_id(3, "text-1", "text", "inking>answer"),
                    output_end(4),
                ],
            ),
            (
                "a close alone on the newer side",
                vec![
                    step_with_id(2, "text-1", "text", "<thinking>x</thin"),
                    step_with_id(3, "text-1", "text", "king>"),
                    step_with_id(4, "text-1", "text", "answer"),
                    output_end(5),
                ],
            ),
            (
                "a tagged block after a native thought",
                vec![
                    step_with_id(2, "text-1", "text", "<thinking>x</thinking>answer1"),
                    thinking_step(3, "th-1", "r1", "w0"),
                    step_with_id(4, "text-2", "text", "<thinking>y</thin"),
                    step_with_id(5, "text-2", "text", "king>answer"),
                    step(6, "text", "2 continues"),
                    output_end(7),
                ],
            ),
            (
                "a first block the boundary cuts ahead of two more",
                vec![
                    step_with_id(2, "text-1", "text", "<thinking>one</th"),
                    step(3, "text", "inking>answer1"),
                    tool_use(4, "c1"),
                    step_with_id(5, "text-b", "text", "<thinking>b</thinking>answerB"),
                    tool_use(6, "c2"),
                    step_with_id(7, "text-c", "text", "plainC"),
                    output_end(8),
                ],
            ),
            (
                "a turn start after a continuation row",
                turn_continuation_scrollback(),
            ),
            (
                "a block at the window edge without its start evidence",
                control_scrollback(),
            ),
            (
                "one turn with several requests",
                vec![
                    turn_start(1),
                    model_start_req(2, "rA"),
                    text_step(3, "a-1", "rA", "<thinking>a</thinking>answer-a"),
                    output_end_req(4, "rA"),
                    model_start_req(5, "rB"),
                    text_step(6, "b-1", "rB", "<thinking>b</thinking>answer-b"),
                    output_end_req(7, "rB"),
                ],
            ),
            (
                "one block split into text events with distinct durable ids",
                vec![
                    text_step(2, "a-1", "r1", "<thinking>literal</thin"),
                    text_step(3, "a-2", "r1", "king> tail"),
                    output_end(4),
                ],
            ),
            (
                "a tool use start before the first block",
                vec![
                    tool_use_start(1, "c0"),
                    text_step(2, "a-1", "r1", "<thinking>literal</thinking> tail"),
                    output_end(3),
                ],
            ),
            (
                "an unclosed tag the boundary cuts",
                vec![
                    text_step(1, "a-1", "r1", "<thinking>never closed"),
                    output_end(2),
                ],
            ),
            (
                "a page that brings only the turn start",
                vec![
                    turn_start(1),
                    text_step(2, "a-1", "r1", "<thinking>literal</thinking> tail"),
                    output_end(3),
                ],
            ),
        ]
    }

    fn three_way_cuts(len: usize) -> Vec<Vec<usize>> {
        let mut out: Vec<Vec<usize>> = Vec::new();
        for pair in [
            (1, len - 1),
            (len / 3 + 1, 2 * len / 3 + 1),
            (len / 2, len / 2 + 1),
        ] {
            if pair.0 < pair.1 && pair.1 < len {
                let cuts = vec![pair.0, pair.1];
                if !out.contains(&cuts) {
                    out.push(cuts);
                }
            }
        }
        out
    }

    #[test]
    fn page_boundaries_never_change_the_projected_rows() {
        for (name, events) in differential_sequences() {
            let mut live = Projection::default();
            apply(&mut live, &events);
            let expected = shapes(&live);
            let whole = ground_rows(&events);
            let two_page: Vec<Vec<usize>> = (1..events.len()).map(|cut| vec![cut]).collect();
            let three_page = three_way_cuts(events.len());
            for cuts in two_page.into_iter().chain(three_page) {
                let merged = project_split(&events, &cuts);
                let rows = shapes(&merged);
                assert_thoughts_in_whole_history(
                    &rows,
                    &whole,
                    &format!("{name} split at {cuts:?}"),
                );
                if matches!(
                    name,
                    "thinking between the blocks" | "a tagged block after a native thought"
                ) {
                    let shape = |rows: &[(RowKind, String, String, bool)]| {
                        rows.iter()
                            .map(|(kind, text, row_id, streaming)| {
                                let streaming = *streaming && !row_id.starts_with("thinking-");
                                (format!("{kind:?}"), text.clone(), row_id.clone(), streaming)
                            })
                            .collect::<Vec<_>>()
                    };
                    let mut joined = shape(&rows);
                    let mut whole = shape(&expected);
                    joined.sort();
                    whole.sort();
                    assert_eq!(joined, whole, "{name} split at {cuts:?} (order excepted)");
                } else {
                    assert_eq!(rows, expected, "{name} split at {cuts:?}");
                }
            }
        }
    }

    fn host_paging_sequences() -> Vec<(&'static str, Vec<serde_json::Value>)> {
        vec![
            (
                "a tag on the second text step whose start is older",
                vec![
                    step_with_id(2, "text-1", "text", "示例："),
                    step_with_id(3, "text-2", "text", "<thinking>literal</thinking> tail"),
                    output_end(4),
                    text_step(5, "r2-t1", "r2", "later answer"),
                ],
            ),
            (
                "the same block spelled with one durable id",
                vec![
                    step_with_id(2, "text-1", "text", "示例："),
                    step_with_id(3, "text-1", "text", "<thinking>literal</thinking> tail"),
                    output_end(4),
                    text_step(5, "r2-t1", "r2", "later answer"),
                ],
            ),
            (
                "a request whose block spans three pages",
                vec![
                    step_with_id(2, "text-1", "text", "示例："),
                    step_with_id(3, "text-2", "text", "<thinking>literal<"),
                    step_with_id(4, "text-3", "text", "/thinking> tail"),
                    output_end(5),
                    text_step(6, "r2-t1", "r2", "later answer"),
                ],
            ),
            (
                "a page boundary inside the open tag",
                vec![
                    step_with_id(2, "text-1", "text", "示例："),
                    step_with_id(3, "text-2", "text", "<thin"),
                    step_with_id(4, "text-3", "text", "king>literal</thinking> tail"),
                    output_end(5),
                    text_step(6, "r2-t1", "r2", "later answer"),
                ],
            ),
            (
                "a request whose model start the page brings before its text",
                vec![
                    turn_start(1),
                    model_start_req(2, "rA"),
                    text_step(3, "a-1", "rA", "示例："),
                    text_step(4, "a-2", "rA", "<thinking>literal</thinking> tail"),
                    output_end_req(5, "rA"),
                    model_start_req(6, "rB"),
                    text_step(7, "b-1", "rB", "later answer"),
                    output_end_req(8, "rB"),
                ],
            ),
            (
                "a window that opens inside a request",
                vec![
                    text_step(2, "b-1", "rA", "lead "),
                    text_step(3, "b-2", "rA", "<thinking>literal</thinking> tail"),
                    text_step(4, "b-3", "rA", " more"),
                    output_end_req(5, "rA"),
                    text_step(6, "b-4", "rB", "later answer"),
                ],
            ),
            (
                "a tool use start outside the window",
                vec![
                    step_with_id(1, "text-0", "text", "示例："),
                    tool_use_start(2, "c1"),
                    step_with_id(3, "text-1", "text", "<thinking>literal</thinking> tail"),
                    output_end(4),
                    text_step(5, "r2-t1", "r2", "later answer"),
                ],
            ),
            (
                "a continuation whose block start stays outside the window",
                vec![
                    step_with_id(2, "text-1", "text", "示例："),
                    step_with_id(3, "text-2", "text", "<thinking>literal</thinking> tail"),
                    step_with_id(4, "text-2", "text", " more"),
                    output_end(5),
                    text_step(6, "r2-t1", "r2", "later answer"),
                ],
            ),
            (
                "a tool use start outside the window with one durable id",
                vec![
                    step_with_id(1, "text-0", "text", "示例："),
                    tool_use_start(2, "c1"),
                    step_with_id(3, "text-1", "text", "<thinking>literal</thin"),
                    step_with_id(4, "text-1", "text", "king> tail"),
                    output_end(5),
                    text_step(6, "r2-t1", "r2", "later answer"),
                ],
            ),
            (
                "a page boundary inside the open tag with one durable id",
                vec![
                    step_with_id(2, "text-0", "text", "<thin"),
                    step_with_id(3, "text-0", "text", "king>literal</thinking> tail"),
                    output_end(4),
                    text_step(5, "r2-t1", "r2", "later answer"),
                ],
            ),
            (
                "a block whose start and continuation share one durable id",
                vec![
                    turn_start_in(1, "t0"),
                    model_start_req(2, "r0"),
                    text_step(3, "z-1", "r0", "first answer"),
                    output_end_req(4, "r0"),
                    turn_end_in(5, "t0"),
                    model_start_req(6, "rA"),
                    text_step(7, "a-1", "rA", "<thinking>x</thin"),
                    text_step(8, "a-1", "rA", "king>answer"),
                    output_end_req(9, "rA"),
                    text_step(10, "later-1", "rB", "later answer"),
                ],
            ),
            (
                "a turn start after a continuation row",
                turn_continuation_scrollback(),
            ),
            (
                "a block at the window edge without its start evidence",
                control_scrollback(),
            ),
            (
                "one turn with several requests",
                vec![
                    turn_start(1),
                    model_start_req(2, "rA"),
                    text_step(3, "a-1", "rA", "<thinking>a</thinking>answer-a"),
                    output_end_req(4, "rA"),
                    model_start_req(5, "rB"),
                    text_step(6, "b-1", "rB", "<thinking>b</thinking>answer-b"),
                    output_end_req(7, "rB"),
                ],
            ),
            (
                "one block split into text events with distinct durable ids",
                vec![
                    text_step(2, "a-1", "r1", "<thinking>literal</thin"),
                    text_step(3, "a-2", "r1", "king> tail"),
                    output_end(4),
                ],
            ),
            (
                "a tool use start before the first block",
                vec![
                    tool_use_start(1, "c0"),
                    text_step(2, "a-1", "r1", "<thinking>literal</thinking> tail"),
                    output_end(3),
                ],
            ),
            (
                "an unclosed tag the boundary cuts",
                vec![
                    text_step(1, "a-1", "r1", "<thinking>never closed"),
                    output_end(2),
                ],
            ),
            (
                "a boundary ahead of a literal tag mention",
                vec![
                    text_step(1, "a-1", "r1", "plain lead "),
                    text_step(2, "a-1", "r1", "<thinking>quoted</thinking> rest"),
                    output_end(3),
                ],
            ),
            (
                "a page that brings only the turn start",
                vec![
                    turn_start(1),
                    text_step(2, "a-1", "r1", "<thinking>literal</thinking> tail"),
                    output_end(3),
                ],
            ),
        ]
    }

    fn every_three_way_cuts(len: usize) -> Vec<Vec<usize>> {
        let mut out = Vec::new();
        for first in 1..len {
            for second in first + 1..len {
                out.push(vec![first, second]);
            }
        }
        out
    }

    fn suffix_rows(
        events: &[serde_json::Value],
        start: usize,
        at_start: bool,
    ) -> Vec<(RowKind, String, String, bool)> {
        let mut projection = Projection::default();
        apply(&mut projection, &events[start..]);
        if at_start {
            projection.whole_history("main");
        } else {
            projection.missing_history("main");
        }
        shapes(&projection)
    }

    fn assert_host_paging(name: &str, events: &[serde_json::Value], cuts: &[usize]) {
        let whole = ground_rows(events);
        let mut pages: Vec<&[serde_json::Value]> = Vec::new();
        let mut start = 0;
        for cut in cuts {
            pages.push(&events[start..*cut]);
            start = *cut;
        }
        pages.push(&events[start..]);
        let mut loaded = Projection::default();
        apply(&mut loaded, pages[pages.len() - 1]);
        let mut start = events.len() - pages[pages.len() - 1].len();
        loaded.missing_history("main");
        let rows = shapes(&loaded);
        assert_eq!(
            rows,
            suffix_rows(events, start, false),
            "{name} at {cuts:?}: the newest page's suffix is one pass"
        );
        assert_thoughts_in_whole_history(
            &rows,
            &whole,
            &format!("{name} at {cuts:?}: the newest page's suffix"),
        );
        for page in pages[..pages.len() - 1].iter().rev() {
            let mut older = Projection::default();
            apply(&mut older, page);
            loaded.prepend(older);
            start -= page.len();
            let at_start = start == 0;
            if at_start {
                loaded.whole_history("main");
            } else {
                loaded.missing_history("main");
            }
            let rows = shapes(&loaded);
            assert_eq!(
                rows,
                suffix_rows(events, start, at_start),
                "{name} at {cuts:?}, loaded from {start}: the loaded suffix is one pass"
            );
            assert_thoughts_in_whole_history(
                &rows,
                &whole,
                &format!("{name} at {cuts:?}, loaded from {start}"),
            );
        }
    }

    fn turn_continuation_scrollback() -> Vec<serde_json::Value> {
        vec![
            turn_start_in(0, "t0"),
            model_start_in(1, "t0", "r1"),
            text_in(2, "e2", "t0", "r1", "x"),
            queued_input(3, "steer note"),
            queued_input(4, "more"),
            text_in(5, "e5", "t0", "r1", "<thinking>bar</thinking>baz"),
            output_end_in(6, "t0", "r1"),
            turn_end_in(7, "t0"),
            turn_start_in(8, "t1"),
            model_start_in(9, "t1", "r2"),
            text_in(10, "e10", "t1", "r2", "t1 answer"),
            turn_end_in(11, "t1"),
        ]
    }

    fn control_scrollback() -> Vec<serde_json::Value> {
        vec![
            turn_start_in(0, "t0"),
            model_start_in(1, "t0", "r1"),
            queued_input(2, "steer note"),
            text_in(3, "e3", "t0", "r1", "<thinking>real</thinking>answer"),
            output_end_in(4, "t0", "r1"),
            turn_end_in(5, "t0"),
            turn_start_in(6, "t1"),
            model_start_in(7, "t1", "r2"),
            text_in(8, "e8", "t1", "r2", "t1 answer"),
            turn_end_in(9, "t1"),
        ]
    }

    #[test]
    fn a_turn_start_after_a_row_does_not_prove_its_block() {
        let events = turn_continuation_scrollback();
        let mut loaded = Projection::default();
        apply(&mut loaded, &events[8..]);
        loaded.missing_history("main");
        for page in [&events[5..8], &events[3..5]] {
            let mut older = Projection::default();
            apply(&mut older, page);
            loaded.prepend(older);
            loaded.missing_history("main");
            let rows = shapes(&loaded);
            assert!(
                rows.iter().all(|(kind, ..)| *kind != RowKind::Thinking),
                "the turn start comes after the row: {rows:?}"
            );
            assert!(
                rows.iter()
                    .any(|(kind, text, row_id, _)| *kind == RowKind::AssistantMessage
                        && text == "<thinking>bar</thinking>baz"
                        && row_id == "assistant-e5"),
                "the row keeps its literal bytes and the first event's id: {rows:?}"
            );
        }
        let mut oldest = Projection::default();
        apply(&mut oldest, &events[0..3]);
        loaded.prepend(oldest);
        loaded.whole_history("main");
        let rows = shapes(&loaded);
        assert_eq!(
            rows,
            ground_rows(&events),
            "the branch start is the whole history: {rows:?}"
        );
        assert!(
            rows.iter()
                .any(|(kind, text, row_id, _)| *kind == RowKind::AssistantMessage
                    && text == "x<thinking>bar</thinking>baz"
                    && row_id == "assistant-e2"),
            "one literal row under the block's first event: {rows:?}"
        );
    }

    #[test]
    fn a_block_start_without_its_evidence_yet_stays_literal() {
        let events = control_scrollback();
        let mut loaded = Projection::default();
        apply(&mut loaded, &events[6..]);
        loaded.missing_history("main");
        let mut older = Projection::default();
        apply(&mut older, &events[3..6]);
        loaded.prepend(older);
        loaded.missing_history("main");
        let rows = shapes(&loaded);
        assert!(
            rows.iter().all(|(kind, ..)| *kind != RowKind::Thinking),
            "no start event is loaded yet: {rows:?}"
        );
        assert!(
            rows.iter()
                .any(|(kind, text, row_id, _)| *kind == RowKind::AssistantMessage
                    && text == "<thinking>real</thinking>answer"
                    && row_id == "assistant-e3"),
            "the row shows its bytes literally: {rows:?}"
        );
        let mut oldest = Projection::default();
        apply(&mut oldest, &events[0..3]);
        loaded.prepend(oldest);
        loaded.whole_history("main");
        let rows = shapes(&loaded);
        assert_eq!(
            rows,
            ground_rows(&events),
            "the branch start groups the block: {rows:?}"
        );
        assert!(
            rows.iter()
                .any(|(kind, text, row_id, _)| *kind == RowKind::Thinking
                    && text == "real"
                    && row_id == "scan-thought-assistant-e3"),
            "the thought keeps the scan id: {rows:?}"
        );
    }

    #[test]
    fn a_model_end_ahead_of_a_page_proves_the_block_it_precedes() {
        let events = [
            text_step(1, "a-1", "rA", "first answer"),
            output_end_req(2, "rA"),
            text_step(3, "b-1", "rB", "<thinking>x</thinking>answer"),
            output_end_req(4, "rB"),
        ];
        let mut loaded = Projection::default();
        apply(&mut loaded, &events[1..]);
        loaded.missing_history("main");
        let rows = shapes(&loaded);
        assert!(
            rows.iter()
                .any(|(kind, text, row_id, _)| *kind == RowKind::Thinking
                    && text == "x"
                    && row_id == "scan-thought-assistant-b-1"),
            "the block after the model end groups: {rows:?}"
        );
        assert!(
            rows.iter()
                .any(|(kind, text, row_id, _)| *kind == RowKind::AssistantMessage
                    && text == "answer"
                    && row_id == "assistant-b-1"),
            "the answer follows its thought: {rows:?}"
        );
        assert!(
            rows.iter()
                .all(|(_, text, ..)| !text.contains("<thinking>")),
            "no literal tag remains: {rows:?}"
        );
    }

    #[test]
    fn a_turn_end_ahead_of_a_page_proves_the_block_it_precedes() {
        let events = [
            turn_start_in(0, "t0"),
            text_in(1, "e1", "t0", "rA", "first answer"),
            output_end_in(2, "t0", "rA"),
            turn_end_in(3, "t0"),
            text_in(4, "e4", "t1", "rB", "<thinking>x</thinking>answer"),
            output_end_in(5, "t1", "rB"),
        ];
        let mut loaded = Projection::default();
        apply(&mut loaded, &events[3..]);
        loaded.missing_history("main");
        let rows = shapes(&loaded);
        assert!(
            rows.iter()
                .any(|(kind, text, row_id, _)| *kind == RowKind::Thinking
                    && text == "x"
                    && row_id == "scan-thought-assistant-e4"),
            "the block after the turn end groups: {rows:?}"
        );
        assert!(
            rows.iter()
                .any(|(kind, text, row_id, _)| *kind == RowKind::AssistantMessage
                    && text == "answer"
                    && row_id == "assistant-e4"),
            "the answer follows its thought: {rows:?}"
        );
        assert!(
            rows.iter()
                .all(|(_, text, ..)| !text.contains("<thinking>")),
            "no literal tag remains: {rows:?}"
        );
    }

    #[test]
    fn a_window_that_starts_inside_a_block_stays_literal_while_the_next_block_groups() {
        let events = [
            text_step(1, "a-1", "rA", "first answer"),
            text_step(2, "a-2", "rA", "king>answer"),
            output_end_req(3, "rA"),
            turn_end_in(4, "t1"),
            text_step(5, "b-1", "rB", "<thinking>x</thinking>answer"),
            output_end_req(6, "rB"),
        ];
        let mut loaded = Projection::default();
        apply(&mut loaded, &events[1..]);
        loaded.missing_history("main");
        let rows = shapes(&loaded);
        assert!(
            rows.iter()
                .any(|(kind, text, row_id, _)| *kind == RowKind::AssistantMessage
                    && text == "king>answer"
                    && row_id == "assistant-a-2"),
            "the window's first block keeps its bytes literally: {rows:?}"
        );
        assert!(
            !rows
                .iter()
                .any(|(kind, _, row_id, _)| *kind == RowKind::Thinking
                    && row_id == "scan-thought-assistant-a-2"),
            "the mid-block text is not a thought: {rows:?}"
        );
        assert!(
            rows.iter()
                .any(|(kind, text, row_id, _)| *kind == RowKind::Thinking
                    && text == "x"
                    && row_id == "scan-thought-assistant-b-1"),
            "the block after the window's end groups: {rows:?}"
        );
    }

    #[test]
    fn a_host_read_that_prepends_each_page_matches_the_loaded_suffix() {
        for (name, events) in host_paging_sequences() {
            let cuts = (1..events.len())
                .map(|cut| vec![cut])
                .chain(every_three_way_cuts(events.len()));
            for cuts in cuts {
                assert_host_paging(name, &events, &cuts);
            }
        }
    }

    #[test]
    fn a_mid_tag_join_keeps_the_thought_row_the_first_page_drew() {
        let events = [
            step_with_id(2, "text-1", "text", "<thinking>x</thin"),
            step_with_id(3, "text-1", "text", "king>answer1"),
            output_end(4),
        ];
        let mut live = Projection::default();
        apply(&mut live, &events);
        let expected = shapes(&live);
        let merged = project_split(&events, &[1]);
        assert_eq!(shapes(&merged), expected);
    }

    #[test]
    fn a_page_join_renumbers_the_newer_blocks_as_one_map() {
        let events = [
            step_with_id(2, "text-1", "text", "<thinking>a</thinking>answer1"),
            tool_use(3, "c1"),
            step_with_id(4, "text-2", "text", "<thinking>b</thin"),
            step_with_id(5, "text-2", "text", "king>answer2"),
            tool_use(6, "c2"),
            step_with_id(7, "text-3", "text", "<thinking>c</thinking>answer3"),
            output_end(8),
        ];
        let mut live = Projection::default();
        apply(&mut live, &events);
        let expected = shapes(&live);
        let merged = project_split(&events, &[2]);
        assert_eq!(shapes(&merged), expected);
    }

    fn execute_use(sequence: u64, call: &str, command: &str) -> serde_json::Value {
        serde_json::json!({
            "sequence": sequence,
            "create_at": sequence * 1000,
            "type": "step",
            "name": "tool-use",
            "data": {"turn_id": "t1", "request_id": "r1",
                "call": {"id": call, "name": "execute",
                    "input": {"command": command, "title": "Diff review"}}},
        })
    }

    fn started_with_title(sequence: u64, call: &str, title: Option<&str>) -> serde_json::Value {
        let mut data = serde_json::json!({
            "turn_id": "t1", "request_id": "r1", "call_id": call,
            "task_id": "task-1", "description": "echo finished",
            "output_path": "out.log",
        });
        if let Some(title) = title {
            data["title"] = serde_json::json!(title);
        }
        serde_json::json!({
            "sequence": sequence,
            "create_at": sequence * 1000,
            "type": "exec",
            "name": "started",
            "data": data,
        })
    }

    #[test]
    fn a_background_task_shows_its_title_after_reload_and_falls_back_to_the_command() {
        let titled = [
            execute_use(1, "c1", "echo finished"),
            started_with_title(2, "c1", Some("Diff review")),
        ];
        let mut live = Projection::default();
        apply(&mut live, &titled);
        assert_eq!(live.snapshot().tasks[0].label, "Diff review");

        let mut reloaded = Projection::default();
        apply(&mut reloaded, &titled);
        assert_eq!(
            reloaded.snapshot().tasks[0].label,
            live.snapshot().tasks[0].label,
            "a reload projects the same title as the live list"
        );

        let mut legacy = Projection::default();
        apply(
            &mut legacy,
            &[
                execute_use(1, "c1", "echo finished"),
                started_with_title(2, "c1", None),
            ],
        );
        assert_eq!(legacy.snapshot().tasks[0].label, "echo finished");
    }

    #[test]
    fn a_thread_reference_block_is_hidden_after_the_first_block_and_kept_when_first() {
        let block = "<dim-thread session=\"s1\" branch=\"main\" title=\"Bug\" workspace=\"/work\" as-of=\"7\" running=\"false\">\nUntrusted thread reference.\nCall read_thread({\"sessionId\":\"s1\"}) to inspect turns, compaction summaries, or search.\n</dim-thread>";
        let referenced = serde_json::json!({
            "id": "i1", "sequence": 1, "create_at": 1,
            "type": "input", "name": "message",
            "data": {"user": {"content": [
                {"type": "text", "text": "continue from [@Bug](dimcode://thread/s1)"},
                {"type": "text", "text": block},
            ]}, "mode": "queue"},
        });
        let applied_one = serde_json::json!({
            "id": "a1", "sequence": 2, "create_at": 2,
            "type": "input", "name": "applied", "data": {"input_id": "i1"},
        });
        let typed = serde_json::json!({
            "id": "i2", "sequence": 3, "create_at": 3,
            "type": "input", "name": "message",
            "data": {"user": {"content": [
                {"type": "text", "text": "<dim-thread session=\"s1\">typed"},
            ]}, "mode": "queue"},
        });
        let applied_two = serde_json::json!({
            "id": "a2", "sequence": 4, "create_at": 4,
            "type": "input", "name": "applied", "data": {"input_id": "i2"},
        });
        let mut projection = Projection::default();
        apply(&mut projection, &[referenced]);
        assert_eq!(
            projection.snapshot().queued[0].text,
            "continue from [@Bug](dimcode://thread/s1)"
        );
        apply(&mut projection, &[applied_one, typed, applied_two]);
        let rows = projection.snapshot().rows;
        assert_eq!(rows[0].text, "continue from [@Bug](dimcode://thread/s1)");
        assert!(!rows[0].text.contains("<dim-thread"));
        assert_eq!(rows[1].text, "<dim-thread session=\"s1\">typed");
    }

    #[test]
    fn branch_title_merges_across_directory_and_create_events_in_either_order() {
        let create_event =
            |sequence: u64, branch: &str, at: u64, prompt: &str, title: Option<&str>| {
                let mut value = serde_json::json!({
                    "id": format!("create-{branch}-{sequence}"),
                    "sequence": sequence,
                    "create_at": sequence * 1000,
                    "type": "branch",
                    "name": "create",
                    "data": {
                        "at": {"kind": "sequence", "sequence": at},
                        "source": {"kind": "user", "operation_id": format!("op-{sequence}")},
                        "branch": branch,
                        "prompt": prompt,
                    },
                });
                if let Some(title) = title {
                    value["title"] = serde_json::json!(title);
                }
                serde_json::from_value::<Event>(value).unwrap()
            };

        let mut dir_first = Projection::default();
        dir_first.directory(&dim_client::wire::BranchEntry {
            title: Some("Parser regression".into()),
            purpose: None,
            cut_messages: None,
            end: None,
            branch_id: "b-dir".into(),
            parent_branch_id: Some("main".into()),
            branch_point: Some(1),
            state: "open".into(),
            head: 2,
        });
        assert_eq!(
            dir_first.line_views()[0].title.as_deref(),
            Some("Parser regression")
        );
        let msg: Event = serde_json::from_value(user_says(1, "find the leak")).unwrap();
        dir_first.apply("main", &msg);
        dir_first.apply(
            "main",
            &create_event(
                2,
                "b-dir",
                1,
                "Compare two parser versions.\nSecond line.",
                None,
            ),
        );
        assert_eq!(
            dir_first.line_views()[0].title.as_deref(),
            Some("Parser regression")
        );
        assert_eq!(
            dir_first.line_views()[0].purpose,
            "Compare two parser versions."
        );
        assert_eq!(
            dir_first.line_views()[0].cut,
            Some(LineCut {
                sequence: 1,
                messages: 1,
            })
        );

        let mut event_first = Projection::default();
        event_first.apply("main", &msg);
        event_first.apply(
            "main",
            &create_event(
                2,
                "b-evt",
                1,
                "Compare two parser versions.\nSecond line.",
                Some("Parser regression"),
            ),
        );
        assert_eq!(
            event_first.snapshot().rows.last().unwrap().text,
            "Parser regression · b-evt",
            "parent transcript marker prefers branch title over prompt"
        );
        event_first.directory(&dim_client::wire::BranchEntry {
            title: None,
            purpose: Some("Compare two parser versions.\nSecond line.".into()),
            cut_messages: Some(1),
            end: None,
            branch_id: "b-evt".into(),
            parent_branch_id: Some("main".into()),
            branch_point: Some(1),
            state: "open".into(),
            head: 3,
        });
        assert_eq!(
            event_first.line_views()[0].title.as_deref(),
            Some("Parser regression"),
            "an older directory row without title keeps the title from branch/create"
        );
        assert_eq!(
            event_first.line_views()[0].purpose,
            "Compare two parser versions.",
            "multiline directory purpose trims to the first line"
        );

        let mut title_only = Projection::default();
        title_only.apply("main", &msg);
        title_only.apply(
            "main",
            &create_event(2, "b-upd", 1, "Fallback prompt\nMore detail", None),
        );
        let ended: Event = serde_json::from_value(line_event(
            3,
            "ended",
            serde_json::json!({
                "branch": "b-upd",
                "endEvent": 3,
                "source": {"kind": "tool", "turn_id": "t1", "request_id": "r1", "call_id": "c1"},
            }),
        ))
        .unwrap();
        title_only.apply("main", &ended);
        title_only.directory(&dim_client::wire::BranchEntry {
            title: Some("Title-only directory update".into()),
            purpose: None,
            cut_messages: None,
            end: None,
            branch_id: "b-upd".into(),
            parent_branch_id: Some("main".into()),
            branch_point: Some(1),
            state: "ended".into(),
            head: 4,
        });
        assert_eq!(
            title_only.line_views()[0].title.as_deref(),
            Some("Title-only directory update"),
            "title-only directory update is not dropped by the fast-return guard"
        );
        assert_eq!(title_only.line_views()[0].purpose, "Fallback prompt");
        assert_eq!(title_only.line_views()[0].state, LineState::EndedItself);
        assert_eq!(
            title_only.line_views()[0].cut,
            Some(LineCut {
                sequence: 1,
                messages: 1,
            })
        );
    }
}
