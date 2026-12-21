use crate::wire::{Configuration, Event, EventContent, Progress};
use crate::{Result, sanitize::safe};
use dim_agent_types::*;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::{self, Write},
};

#[derive(Default)]
struct TextPosition {
    committed: u64,
    printed: u64,
}

#[derive(Clone, Copy, PartialEq)]
enum TextRoute {
    Reply,
    Progress,
}

struct HeldText {
    turn: String,
    request: String,
    text: String,
    route: Option<TextRoute>,
}

#[derive(Clone, PartialEq)]
enum Reply {
    Closed,
    Submitted { submission_id: String },
    Accepted { input_id: String },
    ActiveTurn { input_id: String, turn_id: String },
}

pub struct Display {
    pub mcp_auth_required: HashSet<String>,
    pub model: Option<Configuration>,
    pub model_through: u64,
    pub permission_seen: u64,
    pub json: bool,
    pub cursor: u64,
    pub history_before: Option<u64>,
    pub history_through: u64,
    pub failed: bool,
    pub muted: bool,
    interactive: bool,
    text_open: bool,
    requests: HashMap<String, TextPosition>,
    tools: HashMap<(String, String), String>,
    finished: HashSet<String>,
    completed_tools: HashSet<(String, String)>,
    showed: HashSet<String>,
    shown_failure: Option<String>,
    pub retries: bool,
    retry_seen: HashMap<String, u8>,
    pub final_reply_only: bool,
    input_deleted: bool,
    reply: Reply,
    input_known: bool,
    pending: VecDeque<(Event, bool)>,
    turn: Option<String>,
    request_order: HashMap<String, u64>,
    next_request: u64,
    held: Vec<HeldText>,
    progress_text_open: bool,
}
impl Display {
    pub fn new(interactive: bool, json: bool) -> Self {
        Self {
            mcp_auth_required: HashSet::new(),
            model: None,
            model_through: 0,
            permission_seen: 0,
            json,
            cursor: 0,
            history_before: None,
            history_through: 0,
            failed: false,
            muted: false,
            interactive,
            text_open: false,
            requests: HashMap::new(),
            tools: HashMap::new(),
            finished: HashSet::new(),
            completed_tools: HashSet::new(),
            showed: HashSet::new(),
            shown_failure: None,
            retries: true,
            retry_seen: HashMap::new(),
            final_reply_only: false,
            input_deleted: false,
            reply: Reply::Closed,
            input_known: false,
            pending: VecDeque::new(),
            turn: None,
            request_order: HashMap::new(),
            next_request: 0,
            held: Vec::new(),
            progress_text_open: false,
        }
    }
    pub fn record(&mut self, message: &str) -> Result<()> {
        if self.muted {
            return Ok(());
        }
        self.end_lines()?;
        if self.interactive {
            println!("{}", safe(message));
        } else {
            eprintln!("{}", safe(message));
        }
        Ok(())
    }
    pub fn shell_progress(&mut self, text: &str) -> Result<()> {
        print!("{}", safe(text));
        self.text_open = !text.ends_with('\n');
        io::stdout().flush()?;
        Ok(())
    }
    pub fn finish_text(&mut self) -> Result<()> {
        if self.final_reply_only {
            self.flush_held(TextRoute::Progress)?;
        }
        self.end_lines()
    }
    pub fn submitting(&mut self, submission_id: String) {
        if !self.final_reply_only {
            return;
        }
        self.reply = Reply::Submitted { submission_id };
        self.input_deleted = false;
        self.input_known = false;
        self.pending.clear();
        self.held.clear();
        self.turn = None;
        self.request_order.clear();
    }
    pub fn accepted(&mut self, input_id: String) -> Result<()> {
        if !self.final_reply_only
            || !matches!(self.reply, Reply::Submitted { .. } | Reply::Accepted { .. })
        {
            return Ok(());
        }
        self.input_known = true;
        self.reply = Reply::Accepted { input_id };
        self.replay()
    }
    pub fn close_reply(&mut self) -> Result<()> {
        if !self.final_reply_only || self.reply == Reply::Closed {
            return Ok(());
        }
        self.reply = Reply::Closed;
        self.replay()?;
        self.flush_held(TextRoute::Progress)?;
        self.turn = None;
        self.request_order.clear();
        Ok(())
    }
    pub fn reply_input_deleted(&self) -> bool {
        self.input_deleted
    }
    fn replay(&mut self) -> Result<()> {
        while let Some((event, history)) = self.pending.pop_front() {
            self.dispatch(event, history)?;
        }
        Ok(())
    }
    fn settle(&mut self, turn_id: &str, outcome: &TurnOutcome) -> Result<()> {
        let completed = matches!(outcome, TurnOutcome::Completed { .. });
        let mut last: Option<(String, u64)> = None;
        for held in &self.held {
            if held.turn != turn_id {
                continue;
            }
            let order = self.request_order.get(&held.request).copied().unwrap_or(0);
            if last.as_ref().is_none_or(|(_, seen)| order > *seen) {
                last = Some((held.request.clone(), order));
            }
        }
        let last = last.map(|(request, _)| request);
        for index in 0..self.held.len() {
            if self.held[index].route.is_none() {
                self.held[index].route = Some(
                    if completed && last.as_deref() == Some(self.held[index].request.as_str()) {
                        TextRoute::Reply
                    } else {
                        TextRoute::Progress
                    },
                );
            }
            self.flush(index)?;
        }
        self.reply = Reply::Closed;
        self.held.clear();
        self.request_order.clear();
        Ok(())
    }
    fn end_lines(&mut self) -> Result<()> {
        self.finish_progress()?;
        if self.text_open {
            println!();
            self.text_open = false;
        }
        io::stdout().flush()?;
        Ok(())
    }
    pub fn finish_interrupt(&mut self) -> Result<()> {
        if self.final_reply_only {
            return self.finish_text();
        }
        if !self.json {
            println!();
        }
        Ok(())
    }
    fn show_text(&mut self, text: &str) -> Result<()> {
        if !self.text_open && self.interactive {
            println!("Assistant:");
        }
        print!("{}", safe(text));
        io::stdout().flush()?;
        self.text_open = true;
        Ok(())
    }
    fn live_text(&mut self, text: &str) -> Result<()> {
        if text.is_empty() || self.muted || self.json {
            return Ok(());
        }
        self.show_text(text)
    }
    fn show_progress(&mut self, text: &str) -> Result<()> {
        eprint!("{}", safe(text));
        io::stderr().flush()?;
        self.progress_text_open = true;
        Ok(())
    }
    fn finish_progress(&mut self) -> Result<()> {
        if self.progress_text_open {
            eprintln!();
            self.progress_text_open = false;
        }
        io::stderr().flush()?;
        Ok(())
    }
    fn route_request(&mut self, request: &str, route: TextRoute) -> Result<()> {
        if let Some(index) = self.held.iter().position(|held| held.request == request)
            && self.held[index].route.is_none()
        {
            self.held[index].route = Some(route);
            self.flush(index)?;
        }
        Ok(())
    }
    fn flush(&mut self, index: usize) -> Result<()> {
        let text = std::mem::take(&mut self.held[index].text);
        if text.is_empty() {
            return Ok(());
        }
        match self.held[index].route {
            Some(TextRoute::Reply) => self.show_text(&text),
            _ => self.show_progress(&text),
        }
    }
    fn flush_held(&mut self, route: TextRoute) -> Result<()> {
        for index in 0..self.held.len() {
            self.held[index].route = Some(self.held[index].route.unwrap_or(route));
            self.flush(index)?;
        }
        self.held.clear();
        Ok(())
    }
    fn note_request(&mut self, request: &str) -> u64 {
        if let Some(order) = self.request_order.get(request) {
            return *order;
        }
        let order = self.next_request;
        self.next_request += 1;
        self.request_order.insert(request.to_owned(), order);
        order
    }
    fn demote_before(&mut self, turn: &str, order: u64) -> Result<()> {
        for index in 0..self.held.len() {
            if self.held[index].turn == turn
                && self.held[index].route.is_none()
                && self.request_order.get(&self.held[index].request).copied() < Some(order)
            {
                self.held[index].route = Some(TextRoute::Progress);
                self.flush(index)?;
            }
        }
        Ok(())
    }
    fn observe_request(&mut self, turn: &str, request: &str) -> Result<()> {
        let order = self.note_request(request);
        if self.owns(turn) == Some(false) || self.held.iter().any(|held| held.request == request) {
            return Ok(());
        }
        self.demote_before(turn, order)?;
        self.held.push(HeldText {
            turn: turn.to_owned(),
            request: request.to_owned(),
            text: String::new(),
            route: None,
        });
        Ok(())
    }
    fn owns(&self, turn: &str) -> Option<bool> {
        match &self.reply {
            Reply::Closed => Some(false),
            Reply::Submitted { .. } | Reply::Accepted { .. } => None,
            Reply::ActiveTurn { turn_id, .. } => Some(turn_id == turn),
        }
    }
    fn text(&mut self, turn: &str, request: &str, text: &str) -> Result<()> {
        self.observe_request(turn, request)?;
        if text.is_empty() || self.muted || self.json {
            return Ok(());
        }
        match self.owns(turn) {
            Some(false) => {
                self.route_request(request, TextRoute::Progress)?;
                self.show_progress(text)
            }
            Some(true) | None => self.hold(request, text),
        }
    }
    fn hold(&mut self, request: &str, text: &str) -> Result<()> {
        let index = self
            .held
            .iter()
            .position(|held| held.request == request)
            .expect("a request is observed before its text is held");
        if let Some(route) = self.held[index].route {
            return match route {
                TextRoute::Reply => self.show_text(text),
                TextRoute::Progress => self.show_progress(text),
            };
        }
        self.held[index].text.push_str(text);
        Ok(())
    }
    pub fn progress(&mut self, progress: Progress) -> Result<()> {
        if self.final_reply_only {
            return Ok(());
        }
        let Some(request) = progress.request_id else {
            return Ok(());
        };
        if self.retries {
            match &progress.retry {
                Some(retry) if self.retry_seen.get(&request) != Some(&retry.attempt) => {
                    self.retry_seen.insert(request.clone(), retry.attempt);
                    let line = crate::ui::i18n::tf(
                        "retrying {attempt}/{max} in {seconds} s: {reason}",
                        &[
                            ("attempt", &retry.attempt.to_string()),
                            ("max", &retry.max_attempts.to_string()),
                            (
                                "seconds",
                                &crate::projection::retry_seconds(retry.retry_at_ms).to_string(),
                            ),
                            (
                                "reason",
                                &crate::projection::failure_phrase(
                                    retry.kind,
                                    retry.reason.as_deref(),
                                ),
                            ),
                        ],
                    );
                    self.record(&line)?;
                }
                Some(_) => {}
                None => {
                    self.retry_seen.remove(&request);
                }
            }
        }
        if self.finished.contains(&request) {
            return Ok(());
        }
        let position = self.requests.entry(request.clone()).or_default();
        if progress.text_offset > position.printed {
            return Ok(());
        }
        let count = progress.text.chars().count() as u64;
        let skip = position.printed.saturating_sub(progress.text_offset);
        if skip >= count {
            return Ok(());
        }
        position.printed = progress.text_offset + count;
        self.showed.insert(request.clone());
        let chunk = progress
            .text
            .chars()
            .skip(skip as usize)
            .collect::<String>();
        self.live_text(&chunk)
    }
    pub fn event(&mut self, event: Event, history: bool) -> Result<()> {
        if self.final_reply_only
            && let Reply::Submitted { submission_id } = &self.reply
        {
            let submission_id = submission_id.clone();
            let accepted = !history
                && matches!(&event.content, EventContent::Input(data)
                    if data.submission_id.as_deref() == Some(submission_id.as_str()));
            let input_id = accepted.then(|| event.id.clone());
            self.pending.push_back((event, history));
            return match input_id {
                Some(input_id) => self.accepted(input_id),
                None => Ok(()),
            };
        }
        self.dispatch(event, history)
    }
    fn dispatch(&mut self, event: Event, history: bool) -> Result<()> {
        if let EventContent::Configuration(configuration) = &event.content
            && event.sequence > self.model_through
        {
            self.model = Some(configuration.clone());
            self.model_through = event.sequence;
        }
        if event.sequence <= self.cursor {
            return Ok(());
        }
        self.cursor = event.sequence;
        match event.content {
            EventContent::Input(data) => {
                if history {
                    if let Some(user) = data.user {
                        let text = crate::projection::user_text(&user.content);
                        self.record(&format!("> {text}"))?;
                        for line in crate::projection::context_lines(&user.content) {
                            self.record(&line)?;
                        }
                    } else if let Some(line) = crate::projection::raw_input_line(&data.blocks) {
                        self.record(&line)?;
                    }
                }
            }
            EventContent::ModelStart(data) => {
                if self.final_reply_only {
                    self.observe_request(&data.turn_id, &data.request_id)?;
                }
            }
            EventContent::Text(data) => {
                self.showed.insert(data.request_id.clone());
                let request = data.request_id;
                let turn = data.turn_id;
                let position = self.requests.entry(request.clone()).or_default();
                let count = data.delta.chars().count() as u64;
                let skip = position
                    .printed
                    .saturating_sub(position.committed)
                    .min(count);
                position.committed += count;
                position.printed = position.printed.max(position.committed);
                let delta = data.delta.chars().skip(skip as usize).collect::<String>();
                if self.final_reply_only {
                    self.text(&turn, &request, &delta)?;
                } else {
                    self.live_text(&delta)?;
                }
            }
            EventContent::ToolUse(data) => {
                if self.final_reply_only {
                    self.observe_request(&data.turn_id, &data.request_id)?;
                    self.route_request(&data.request_id, TextRoute::Progress)?;
                }
                self.tools.insert(
                    (data.request_id.clone(), data.call.id.clone()),
                    data.call.name.clone(),
                );
                self.showed.insert(data.request_id.clone());
                self.record(&format!("[tool] {}", data.call.name))?;
            }
            EventContent::ToolCompleted(data) => {
                self.tool_result(&data.request_id, data.call_id, data.result.is_error)?;
            }
            EventContent::ToolResult(data) => {
                for result in data.results {
                    self.tool_result(&data.request_id, result.call_id, result.result.is_error)?;
                }
            }
            EventContent::ModelEnd(data) => {
                self.finished.insert(data.request_id.clone());
                let incomplete = self.showed.remove(&data.request_id);
                self.retry_seen.remove(&data.request_id);
                if self.final_reply_only {
                    self.observe_request(&data.turn_id, &data.request_id)?;
                    match &data.outcome {
                        ModelOutputOutcome::Completed {
                            finish_reason: FinishReason::ToolUse,
                        }
                        | ModelOutputOutcome::Failed { .. }
                        | ModelOutputOutcome::Cancelled { .. } => {
                            self.route_request(&data.request_id, TextRoute::Progress)?
                        }
                        ModelOutputOutcome::Completed { .. } => {}
                    }
                }
                self.end_lines()?;
                if let ModelOutputOutcome::Failed {
                    error,
                    presentation,
                    failure,
                    ..
                } = data.outcome
                {
                    let presentation = presentation.filter(|value| {
                        crate::model::view::PlanRecovery::from_presentation(value).is_none()
                    });
                    let line = match (presentation, failure) {
                        (Some(presentation), _) => Some(format!(
                            "[failed] {}: {}{}",
                            presentation.source,
                            presentation
                                .server_message
                                .as_deref()
                                .unwrap_or(&presentation.reason),
                            presentation
                                .action
                                .map(|action| format!(". {action}"))
                                .unwrap_or_default(),
                        )),
                        (None, Some(failure)) => Some(format!(
                            "[failed] {}",
                            crate::projection::failure_line(&failure, incomplete)
                        )),
                        (None, None) => None,
                    };
                    if let Some(line) = line {
                        self.record(&line)?;
                        self.shown_failure = Some(error);
                    }
                }
            }
            EventContent::CompactionStart(_) => self.record("[context] Compacting")?,
            EventContent::CompactionSummary(_) => self.record("[context] Compacted")?,
            EventContent::Compaction(data) => {
                self.record(match data.outcome {
                    ContextCompactionResult::Completed { .. } => "[context] Compacted",
                    ContextCompactionResult::Skipped { .. } => "[context] Compaction skipped",
                    ContextCompactionResult::Failed { .. } => "[context] Compaction failed",
                    ContextCompactionResult::Cancelled { .. } => "[context] Compaction cancelled",
                })?;
            }
            EventContent::TurnStart(data) => {
                self.turn = Some(data.turn_id);
            }
            EventContent::InputConsumed(data) => {
                let input = data.input_id;
                let accepted = match &self.reply {
                    Reply::Accepted { input_id } if *input_id == input => Some(input_id.clone()),
                    _ => None,
                };
                if let (Some(input_id), Some(turn)) = (accepted, self.turn.clone()) {
                    self.reply = Reply::ActiveTurn {
                        input_id,
                        turn_id: turn,
                    };
                }
            }
            EventContent::InputDeleted(data) => {
                if !self.final_reply_only {
                    return Ok(());
                }
                let input = data.input_id;
                let submitted = matches!(
                    &self.reply,
                    Reply::Accepted { input_id } | Reply::ActiveTurn { input_id, .. }
                        if *input_id == input
                );
                if submitted {
                    self.flush_held(TextRoute::Progress)?;
                    self.record("The submitted input was deleted before its turn ended")?;
                    self.input_deleted = true;
                    self.close_reply()?;
                }
            }
            EventContent::TurnEnd(data) => {
                let own = matches!(
                    &self.reply,
                    Reply::ActiveTurn { turn_id, .. } if *turn_id == data.turn_id
                );
                if own {
                    self.settle(&data.turn_id, &data.outcome)?;
                }
                if self.turn.as_deref() == Some(data.turn_id.as_str()) {
                    self.turn = None;
                }
                if own || !matches!(self.reply, Reply::ActiveTurn { .. }) {
                    self.finish_text()?;
                }
                let attributed = own || !self.input_known;
                let presented = self.shown_failure.take();
                match data.outcome {
                    TurnOutcome::Failed { error } => {
                        if attributed {
                            self.failed = true;
                        }
                        if presented.as_deref() != Some(error.as_str()) {
                            self.record(
                                "[failed] Model or turn failed; see the private daemon log for details",
                            )?;
                        }
                    }
                    TurnOutcome::Cancelled { .. } => self.record("[stopped]")?,
                    _ => {}
                }
                if own || !matches!(self.reply, Reply::ActiveTurn { .. }) {
                    self.requests.clear();
                }
            }
            EventContent::ApprovalReview(data) => match data.outcome {
                dim_agent_types::ReviewOutcome::Allow => {
                    self.record(&format!("[auto-review] allowed {}", data.tool_name))?;
                }
                dim_agent_types::ReviewOutcome::Deny => {
                    self.record(&format!(
                        "[auto-review] denied {}: {}",
                        data.tool_name, data.reason
                    ))?;
                }
                dim_agent_types::ReviewOutcome::RequireUserApproval
                | dim_agent_types::ReviewOutcome::Fallback => {}
            },
            _ => {}
        }
        Ok(())
    }
    fn tool_result(
        &mut self,
        request_id: &str,
        call_id: String,
        is_error: Option<bool>,
    ) -> Result<()> {
        let identity = (request_id.to_owned(), call_id.clone());
        if !self.completed_tools.insert(identity.clone()) {
            return Ok(());
        }
        let name = self.tools.remove(&identity).unwrap_or(call_id);
        self.record(&format!(
            "[{}] {name}",
            if is_error == Some(true) {
                "failed"
            } else {
                "done"
            }
        ))
    }
}
