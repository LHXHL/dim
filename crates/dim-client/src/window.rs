use crate::wire::{BranchDirectory, DisplayPage, Event, EventContent, HistoryWindow};
use dim_agent_types::CollaborationDelivery;
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};

pub const INITIAL_ENTRIES: u32 = 16;
pub const INITIAL_ENTRIES_LIMIT: usize = 128;
pub const EARLIER_ENTRIES: u32 = 32;
pub const EARLIER_ENTRIES_LIMIT: usize = 256;
pub const LOAD_ROW_IDENTITY_LIMIT: usize = 100;

pub struct AncestorSegmentSpec {
    pub branch_id: String,
    pub cut: u64,
}

pub fn ancestor_segments(
    directory: &BranchDirectory,
    branch_id: &str,
) -> (Vec<AncestorSegmentSpec>, bool) {
    let mut segments = Vec::new();
    let mut visited = HashSet::from([branch_id.to_owned()]);
    let mut current = branch_id.to_owned();
    let mut reaches_root = false;
    while let Some(entry) = directory
        .branches
        .iter()
        .find(|entry| entry.branch_id == current)
    {
        let (Some(parent), Some(cut)) = (entry.parent_branch_id.clone(), entry.branch_point) else {
            reaches_root = entry.parent_branch_id.is_none();
            break;
        };
        if !visited.insert(parent.clone()) {
            break;
        }
        if !directory
            .branches
            .iter()
            .any(|entry| entry.branch_id == parent)
        {
            break;
        }
        if cut > 0 {
            segments.push(AncestorSegmentSpec {
                branch_id: parent.clone(),
                cut,
            });
        }
        current = parent;
    }
    (segments, reaches_root)
}

#[derive(Default)]
pub struct InheritedEvents {
    completed: HashSet<String>,
    compacted: HashSet<u64>,
}

impl InheritedEvents {
    pub fn observe(&mut self, event: &Event) {
        let Self {
            completed,
            compacted,
        } = self;
        match &event.content {
            EventContent::ExecEnded(data) => {
                completed.insert(data.task_id.clone());
            }
            EventContent::CollaborationResult(data) => {
                completed.insert(data.request_event_id.clone());
            }
            EventContent::CollaborationDelivered(data)
                if matches!(data.delivery, CollaborationDelivery::Error { .. }) =>
            {
                completed.insert(data.op_event_id.clone());
            }
            EventContent::Compaction(data) => {
                compacted.insert(data.start.unwrap_or(event.sequence));
            }
            EventContent::CompactionSummary(data) => {
                compacted.insert(data.start.unwrap_or(event.sequence));
            }
            _ => {}
        }
    }

    pub fn includes(&self, event: &Event) -> bool {
        let Self {
            completed,
            compacted,
        } = self;
        match &event.content {
            EventContent::ExecStarted(data) => completed.contains(&data.task_id),
            EventContent::CollaborationRequest(_) => completed.contains(&event.id),
            EventContent::CollaborationDelivered(data) => completed.contains(&data.op_event_id),
            EventContent::CompactionStart(_) => compacted.contains(&event.sequence),
            _ => true,
        }
    }
}

pub fn settle_inherited_events(mut events: Vec<Event>) -> Vec<Event> {
    let mut inherited = InheritedEvents::default();
    for event in &events {
        inherited.observe(event);
    }
    events.retain(|event| inherited.includes(event));
    events
}

pub fn count_row_identities(events: &[Event]) -> usize {
    let mut rows = HashSet::new();
    for event in events {
        rows_of(event, |row| {
            rows.insert(row);
        });
    }
    rows.len()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DisplayMode {
    #[default]
    Legacy,
    Tail,
    Transcript,
    Entries,
}

impl DisplayMode {
    pub fn negotiate(offers: impl Fn(&str) -> bool) -> Self {
        if !(offers("session.history.display") && offers("session.history.detail")) {
            return Self::Legacy;
        }
        let tail = offers("session.history.display.tail");
        let transcript = offers("session.history.display.transcript");
        if tail && transcript && offers("session.history.display.entries") {
            Self::Entries
        } else if transcript {
            Self::Transcript
        } else if tail {
            Self::Tail
        } else {
            Self::Legacy
        }
    }

    pub fn is_transcript(self) -> bool {
        matches!(self, Self::Transcript | Self::Entries)
    }

    pub fn page_params(
        self,
        session: &str,
        branch: &str,
        before: Option<u64>,
        through: Option<u64>,
        limit: usize,
    ) -> Value {
        let (latest_turn, tail, transcript, entries) = match self {
            Self::Entries => (
                None,
                Some(true),
                Some(true),
                Some(if before.is_none() {
                    INITIAL_ENTRIES
                } else {
                    EARLIER_ENTRIES
                }),
            ),
            Self::Transcript => (None, Some(true), Some(true), None),
            Self::Tail => (None, Some(true), None, None),
            Self::Legacy => (before.is_none().then_some(true), None, None, None),
        };
        serde_json::to_value(WindowParams {
            session_id: session,
            branch_id: branch,
            limit,
            through,
            before,
            latest_turn,
            tail,
            transcript,
            entries,
        })
        .expect("window params serialize")
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WindowParams<'a> {
    session_id: &'a str,
    branch_id: &'a str,
    limit: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    through: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    before: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    latest_turn: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tail: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    transcript: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    entries: Option<u32>,
}

#[derive(Default)]
struct ThoughtBoundary {
    turn_end: Option<u64>,
    requests: HashMap<String, ClosedThought>,
}

struct ClosedThought {
    closed_at: u64,
    first: Option<Event>,
    suffix: Vec<String>,
}

impl ClosedThought {
    fn ending(at: u64) -> Self {
        Self {
            closed_at: at,
            first: None,
            suffix: Vec::new(),
        }
    }

    fn prepend(&mut self, event: Event) {
        if let Some(previous) = self.first.replace(event) {
            let EventContent::Thinking(data) = previous.content else {
                unreachable!()
            };
            self.suffix.push(data.delta);
        }
    }

    fn emit(self, rows: &mut Vec<Event>) {
        let Some(mut first) = self.first else { return };
        let EventContent::Thinking(mut data) = first.content else {
            unreachable!()
        };
        for delta in self.suffix.into_iter().rev() {
            data.delta.push_str(&delta);
        }
        first.content = EventContent::SettledThinking(data, self.closed_at);
        rows.push(first);
    }
}

impl ThoughtBoundary {
    fn finish(&mut self, rows: &mut Vec<Event>) {
        for (_, thought) in self.requests.drain() {
            thought.emit(rows);
        }
        self.turn_end = None;
    }

    fn page(&mut self, events: Vec<Event>, at_start: bool) -> Vec<Event> {
        let mut rows = Vec::with_capacity(events.len());
        for event in events.into_iter().rev() {
            let request = match &event.content {
                EventContent::Text(data) => Some(&data.request_id),
                EventContent::ToolUseStart(data) => Some(&data.request_id),
                EventContent::ToolUse(data) => Some(&data.request_id),
                EventContent::ModelEnd(data) => Some(&data.request_id),
                EventContent::ModelStart(data) => Some(&data.request_id),
                EventContent::ToolResult(data) if data.call_event_id.is_some() => {
                    self.finish(&mut rows);
                    None
                }
                EventContent::InputConsumed(_)
                | EventContent::TurnStart(_)
                | EventContent::TurnEnd(_) => {
                    self.finish(&mut rows);
                    if matches!(event.content, EventContent::TurnEnd(_)) {
                        self.turn_end = Some(event.create_at);
                    }
                    None
                }
                EventContent::Thinking(data) => {
                    let thought = match self.turn_end {
                        Some(at) => Some(
                            self.requests
                                .entry(data.request_id.clone())
                                .or_insert_with(|| ClosedThought::ending(at)),
                        ),
                        None => self.requests.get_mut(&data.request_id),
                    };
                    if let Some(thought) = thought {
                        thought.prepend(event);
                        continue;
                    }
                    None
                }
                _ => None,
            };
            if let Some(request) = request {
                if let Some(thought) = self.requests.remove(request) {
                    thought.emit(&mut rows);
                }
                if !matches!(event.content, EventContent::ModelStart(_)) {
                    self.requests
                        .insert(request.clone(), ClosedThought::ending(event.create_at));
                }
            }
            rows.push(event);
        }
        if at_start {
            self.finish(&mut rows);
        }
        rows.sort_unstable_by_key(|event| event.sequence);
        rows
    }
}

pub struct Window {
    pub before: Option<u64>,
    pub through: Option<u64>,
    pages: VecDeque<(Option<u64>, Vec<Event>)>,
    input_continuations: Vec<Event>,
    thoughts: ThoughtBoundary,
    initial: bool,
    dropped: bool,
}

impl Default for Window {
    fn default() -> Self {
        Self {
            before: None,
            through: None,
            pages: VecDeque::new(),
            input_continuations: Vec::new(),
            thoughts: ThoughtBoundary::default(),
            initial: true,
            dropped: false,
        }
    }
}

const INITIAL_PAGE_EVENTS: usize = 64;
const EARLIER_PAGE_EVENTS: usize = 256;
const INITIAL_TRANSCRIPT_PAGE_EVENTS: usize = 32;
const MAX_PAGES_PER_LOAD: usize = 4;
const TAKE_ROW_IDENTITY_BUDGET: usize = 300;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum RowIdentityKind {
    Input,
    Text,
    Tool,
    Compaction,
}

impl Window {
    pub fn earlier(before: u64, through: u64) -> Self {
        Self {
            before: Some(before),
            through: Some(through),
            initial: false,
            ..Self::default()
        }
    }

    pub fn page(before: Option<u64>, through: Option<u64>) -> Self {
        Self {
            before,
            through,
            initial: false,
            ..Self::default()
        }
    }

    pub fn through(cut: u64) -> Self {
        Self {
            through: Some(cut),
            initial: false,
            ..Self::default()
        }
    }

    pub fn push_display(&mut self, page: DisplayPage, mode: DisplayMode) -> crate::Result<bool> {
        let done = page.done();
        let stop = self.push(page.into())?;
        if mode.is_transcript() && done {
            self.before = None;
        }
        Ok(stop || self.before.is_none())
    }

    pub fn params(&self, session: &str, branch: &str) -> Value {
        self.params_with_display(session, branch, DisplayMode::Legacy)
    }

    pub fn params_with_display(&self, session: &str, branch: &str, mode: DisplayMode) -> Value {
        let limit = match mode {
            DisplayMode::Entries => {
                if self.before.is_none() {
                    INITIAL_ENTRIES_LIMIT
                } else {
                    EARLIER_ENTRIES_LIMIT
                }
            }
            DisplayMode::Transcript => {
                if self.initial && self.pages.is_empty() {
                    INITIAL_TRANSCRIPT_PAGE_EVENTS
                } else if self.initial {
                    INITIAL_PAGE_EVENTS
                } else {
                    EARLIER_PAGE_EVENTS
                }
            }
            DisplayMode::Tail | DisplayMode::Legacy => {
                if self.initial {
                    INITIAL_PAGE_EVENTS
                } else {
                    EARLIER_PAGE_EVENTS
                }
            }
        };
        mode.page_params(session, branch, self.before, self.through, limit)
    }

    pub fn push(&mut self, page: HistoryWindow) -> crate::Result<bool> {
        let before = page.next(self.before, self.through)?;
        let events = page
            .events
            .into_iter()
            .map(serde_json::from_value)
            .collect::<serde_json::Result<_>>()?;
        self.before = before;
        self.through = Some(page.through);
        self.pages.push_front((page.next_before, events));
        let mut rows = HashSet::new();
        for event in self.pages.iter().flat_map(|(_, events)| events) {
            rows_of(event, |row| {
                rows.insert(row);
            });
        }
        Ok(self.before.is_none()
            || self.pages.len() >= MAX_PAGES_PER_LOAD
            || rows.len() >= LOAD_ROW_IDENTITY_LIMIT
            || (self.initial && !rows.is_empty()))
    }

    pub fn take(&mut self) -> Vec<Event> {
        self.initial = false;
        let mut rows = HashSet::new();
        let mut keep = 0;
        for (_, events) in self.pages.iter().rev() {
            let previous_rows = rows.len();
            for event in events {
                rows_of(event, |row| {
                    rows.insert(row);
                });
            }
            if previous_rows > 0 && rows.len() > TAKE_ROW_IDENTITY_BUDGET {
                break;
            }
            keep += 1;
        }
        let skip = self.pages.len() - keep;
        self.dropped = skip > 0;
        if skip > 0 {
            self.pages.drain(..skip);
            self.before = self
                .pages
                .front()
                .and_then(|(before, _)| *before)
                .filter(|before| *before > 1);
        }
        std::mem::take(&mut self.pages)
            .into_iter()
            .flat_map(|(_, events)| events)
            .collect()
    }

    pub fn take_transcript(&mut self, at_start: bool) -> Vec<Event> {
        let events = self.take();
        let mut events = self
            .thoughts
            .page(events, self.before.is_none() || at_start && !self.dropped);
        events.append(&mut self.input_continuations);
        if self.before.is_some() {
            let written: HashSet<_> = events
                .iter()
                .filter(|event| matches!(event.content, EventContent::Input(_)))
                .map(|event| event.id.clone())
                .collect();
            self.input_continuations
                .extend(events.extract_if(.., |event| match &event.content {
                    EventContent::InputApplied(data) => !written.contains(&data.input_id),
                    EventContent::InputConsumed(data) => !written.contains(&data.input_id),
                    EventContent::InputDeleted(data) => !written.contains(&data.input_id),
                    _ => false,
                }));
        }
        events
    }

    pub fn dropped_pages(&self) -> bool {
        self.dropped
    }
}

fn rows_of<'a>(event: &'a Event, mut row: impl FnMut((RowIdentityKind, &'a str, &'a str))) {
    match &event.content {
        EventContent::Input(data) if data.user.is_some() => {
            row((RowIdentityKind::Input, &event.id, ""))
        }
        EventContent::Text(data) if !data.delta.is_empty() => {
            row((RowIdentityKind::Text, &data.request_id, ""))
        }
        EventContent::ToolUse(data) => {
            row((RowIdentityKind::Tool, &data.request_id, &data.call.id))
        }
        EventContent::ToolCompleted(data) => {
            row((RowIdentityKind::Tool, &data.request_id, &data.call_id))
        }
        EventContent::ToolResult(data) => {
            for result in &data.results {
                row((RowIdentityKind::Tool, &data.request_id, &result.call_id));
            }
        }
        EventContent::CompactionStart(_)
        | EventContent::Compaction(_)
        | EventContent::CompactionSummary(_) => row((RowIdentityKind::Compaction, &event.id, "")),
        _ => {}
    }
}
