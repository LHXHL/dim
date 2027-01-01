use super::*;
use crate::interaction::Approval;
use crate::projection::{presentation, preview, tool_id};
use dim_agent_types::{
    ExecStatus, McpToolIdentity, PendingExec, ToolContent, ToolContentBlock, ToolResult,
};
use std::collections::BTreeMap;
use v2::{SessionUpdate as Update, ToolCallStatus as Status, ToolCallUpdate as Call, ToolKind};

#[derive(PartialEq)]
pub(in crate::gateway) enum View<'a> {
    Current,
    Recovering,
    Tracked(&'a str),
    Switching(&'a str),
}

#[derive(Clone)]
enum Origin {
    Approval,
    Event(u64),
}

#[derive(Clone)]
enum History {
    Current,
    Interrupted,
    Superseded,
    Ended(Status),
    Unread(Option<Status>),
}

fn unfinished_status(outcome: &TurnOutcome) -> Status {
    if matches!(outcome, TurnOutcome::Failed { .. }) {
        Status::Failed
    } else {
        Status::Cancelled
    }
}

#[derive(Clone)]
pub(in crate::gateway) struct Record {
    pub(in crate::gateway) call: Call,
    branch: String,
    turn: String,
    task: Option<String>,
    pub(in crate::gateway) sequence: u64,
    origin: Origin,
    exited: bool,
    deferred: bool,
    before_history: Option<Box<Call>>,
    history: History,
}

pub(in crate::gateway) fn terminal(call: &Call) -> bool {
    matches!(
        call.status.value(),
        Some(Status::Completed | Status::Failed | Status::Cancelled)
    )
}

#[derive(Default)]
pub(in crate::gateway) struct Tools {
    replay: bool,
    snapshot: bool,
    exec_through: Option<u64>,
    preparing: Vec<(Arc<OnceLock<bool>>, Record)>,
    records: BTreeMap<String, Record>,
    finished: HashMap<String, Status>,
    finished_tasks: HashSet<(String, String)>,
    exits: HashMap<(String, String), (Status, ToolResult)>,
}

#[derive(Default)]
pub(crate) struct Interrupted {
    calls: BTreeMap<String, Record>,
    incomplete: bool,
}

impl Interrupted {
    pub(in crate::gateway) fn retries_only(&mut self) {
        self.calls
            .retain(|_, r| matches!(r.history, History::Unread(_)));
    }

    pub(in crate::gateway) async fn lookup(
        &mut self,
        rpc: &Rpc,
        id: &str,
        branch: &str,
        stop_at: u64,
        through: Option<u64>,
        turn_ids: bool,
    ) -> Result<(), Error> {
        self.calls.retain(|_, r| r.branch == branch);
        let Some(after) = self
            .calls
            .values()
            .map(|r| {
                match r.origin {
                    Origin::Event(at) => at,
                    Origin::Approval => r.sequence,
                }
                .saturating_sub(1)
            })
            .min()
            .filter(|&at| at < stop_at)
        else {
            return Ok(());
        };
        let Some(through) = through.filter(|&end| end >= stop_at) else {
            self.incomplete = true;
            return Ok(());
        };
        let mut tools = Tools {
            records: std::mem::take(&mut self.calls),
            ..Tools::default()
        };
        let result = resume::step(resume::scan(rpc, id, branch, after, through, |event| {
            if event.sequence > stop_at {
                return true;
            }
            if matches!(
                event.content,
                EventContent::ToolResult(_)
                    | EventContent::ExecStarted(_)
                    | EventContent::ExecEnded(_)
            ) {
                tools.event(
                    branch,
                    "",
                    &event.content,
                    event.sequence,
                    View::Tracked(branch),
                    &mut Vec::new(),
                    turn_ids,
                );
            }
            event.sequence == stop_at
        }))
        .await;
        if let Err(error) = result {
            if !degradable(&error) {
                return Err(error);
            }
            self.incomplete = !resume::history_too_large(&error);
            for r in tools.records.values_mut() {
                if !terminal(&r.call) {
                    r.task = None;
                }
            }
        }
        self.calls = tools.records;
        Ok(())
    }
}

fn describe(
    id: String,
    cwd: &Path,
    name: &str,
    input: Value,
    mcp: Option<&McpToolIdentity>,
) -> Call {
    let display = presentation(cwd, name, &input, mcp);
    let kind = match display.kind {
        acp::ToolKind::Read => ToolKind::Read,
        acp::ToolKind::Edit => ToolKind::Edit,
        acp::ToolKind::Search => ToolKind::Search,
        acp::ToolKind::Execute => ToolKind::Execute,
        acp::ToolKind::Fetch => ToolKind::Fetch,
        _ => ToolKind::Other,
    };
    let mut call = Call::new(id)
        .name(name.to_owned())
        .title(display.title)
        .kind(kind)
        .status(Status::Pending);
    if !input.is_null() {
        call = call.raw_input(input);
    }
    if !display.locations.is_empty() {
        call = call.locations(
            display
                .locations
                .into_iter()
                .map(|location| v2::ToolCallLocation::new(location.path).line(location.line))
                .collect::<Vec<_>>(),
        );
    }
    call
}

fn text(value: impl Into<String>) -> v2::ToolCallContent {
    Block::Text(v2::TextContent::new(value)).into()
}

pub(in crate::gateway) const IMAGE_READ_LIMIT: std::time::Duration =
    std::time::Duration::from_secs(10);
const IMAGE_BUDGET: usize = crate::FRAME_LIMIT / 2;
const OVERSIZED_IMAGE: &str = "[Image omitted: the result exceeds the output frame limit.]";

fn image(image: v2::ImageContent, available: &mut usize) -> v2::ToolCallContent {
    let block: v2::ToolCallContent = Block::Image(image).into();
    let size = serde_json::to_vec(&block)
        .expect("tool content is JSON")
        .len();
    if size > *available {
        return text(OVERSIZED_IMAGE);
    }
    *available -= size;
    block
}

fn requires_verbatim(component: &str) -> bool {
    let stem = component
        .split('.')
        .next()
        .unwrap()
        .trim_end()
        .to_ascii_uppercase();
    component.ends_with(['.', ' '])
        || matches!(
            stem.as_str(),
            "AUX" | "CON" | "NUL" | "PRN" | "CONIN$" | "CONOUT$"
        )
        || matches!(
            stem.strip_prefix("COM")
                .or_else(|| stem.strip_prefix("LPT")),
            Some("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
        )
}

fn file_path(raw: &str) -> Option<String> {
    if raw.contains('\0') {
        return None;
    }
    if raw.starts_with('/') {
        return Some(raw.to_owned());
    }
    let verbatim = raw.strip_prefix(r"\\?\");
    let path = match verbatim.and_then(|s| s.split_at_checked(4)) {
        Some((prefix, rest)) if prefix.eq_ignore_ascii_case(r"UNC\") => format!(r"\\{rest}"),
        _ => verbatim.unwrap_or(raw).to_owned(),
    };
    let drive = matches!(
        path.as_bytes(),
        [b'a'..=b'z' | b'A'..=b'Z', b':', b'\\' | b'/', ..]
    );
    let unc = path
        .strip_prefix(r"\\")
        .and_then(|s| s.split_once('\\'))
        .is_some_and(|(host, share)| {
            !host.is_empty() && !share.starts_with('\\') && !share.is_empty()
        });
    if !drive && !unc {
        return None;
    }
    if verbatim.is_some()
        && (path.encode_utf16().count() >= 260 || path.split('\\').any(requires_verbatim))
    {
        return Some(raw.to_owned());
    }
    Some(path)
}

fn git_path(path: &str) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for b in path.bytes() {
        match b {
            b'"' | b'\\' => write!(out, "\\{}", b as char).unwrap(),
            7..=13 => {
                out.push_str([r"\a", r"\b", r"\t", r"\n", r"\v", r"\f", r"\r"][(b - 7) as usize])
            }
            b' '..=b'~' => out.push(b as char),
            _ => write!(out, "\\{b:03o}").unwrap(),
        }
    }
    if out == path {
        out
    } else {
        format!("\"{out}\"")
    }
}

fn file_diff(change: &Value) -> Option<v2::ToolCallContent> {
    let path = file_path(change.get("path")?.as_str()?)?;
    let (entry, mode) = match change.get("operation")?.as_str()? {
        "add" => (v2::DiffChange::add(path.as_str()), "new file mode 100644\n"),
        "modify" => (v2::DiffChange::modify(path.as_str()), ""),
        _ => return None,
    };
    let Some(hunks) = change.get("hunks") else {
        return Some(v2::Diff::new(vec![entry]).into());
    };
    let hunks = hunks.as_str().filter(|h| h.starts_with("@@ "))?;
    let name = git_path(&path);
    let tab = if path.contains(' ') { "\t" } else { "" };
    let new = format!("{name}{tab}");
    let old = if mode.is_empty() { &new } else { "/dev/null" };
    let patch = format!("diff --git {name} {name}\n{mode}--- {old}\n+++ {new}\n{hunks}");
    Some(v2::Diff::patch(patch, vec![entry]).into())
}

#[derive(Clone)]
pub(in crate::gateway) struct Output {
    content: Vec<v2::ToolCallContent>,
    files: Vec<(usize, String, String)>,
    available: usize,
}

fn render(result: &ToolContent, diff: Option<v2::ToolCallContent>, missing: &str) -> Output {
    let mut available = IMAGE_BUDGET;
    let mut files = Vec::new();
    let mut content = Vec::new();
    match result {
        ToolContent::Text(_) => content.push(text(preview(result))),
        ToolContent::Blocks(blocks) => {
            if let Some(diff) = &diff {
                available =
                    available.saturating_sub(serde_json::to_vec(diff).expect("diff is JSON").len());
            }
            for block in blocks {
                match block {
                    ToolContentBlock::Text { text: value } => {
                        content.push(text(preview(&ToolContent::Text(value.clone()))))
                    }
                    ToolContentBlock::Image { source } => {
                        if let Some(file) = &source.file_id {
                            files.push((content.len(), file.clone(), source.media_type.clone()));
                            content.push(text(missing));
                        } else if let Some(data) = &source.data {
                            content.push(image(
                                v2::ImageContent::new(data, &source.media_type),
                                &mut available,
                            ));
                        }
                    }
                }
            }
        }
    }
    content.extend(diff);
    Output {
        content,
        files,
        available,
    }
}

impl ImageRead {
    pub(in crate::gateway) fn queued_bytes(&self) -> Result<usize, Error> {
        match self {
            Self::User(user) => resume::size(user),
            Self::Tool { call, output, .. } => {
                resume::size(&(call, &output.content, &output.files))
            }
        }
    }

    pub(in crate::gateway) fn interrupted(self) -> Option<Update> {
        let Self::Tool { call, output, .. } = self else {
            return None;
        };
        Some(Update::ToolCallUpdate((*call).content(output.content)))
    }
}

pub(super) async fn loaded_result(
    attachments: ReplayReader<'_>,
    id: &str,
    call: Call,
    result: Output,
    deadline: tokio::time::Instant,
) -> Result<Update, Error> {
    let Output {
        content: mut output,
        files,
        mut available,
    } = result;
    let mut fallback = output.clone();
    for &(index, ..) in &files {
        fallback[index] = text(OVERSIZED_IMAGE);
    }
    let fallback = Update::ToolCallUpdate(call.clone().content(fallback));
    let overhead = serde_json::to_vec(&v2::UpdateSessionNotification::new(id, fallback))
        .expect("tool update is JSON")
        .len()
        + resume::UPDATE_OVERHEAD_BYTES;
    available = available.min(crate::FRAME_LIMIT.saturating_sub(overhead));
    for (index, file, media) in files {
        let data = if attachments.static_read.is_some() {
            attachments.data(id, &file).await?
        } else {
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            match tokio::time::timeout_at(deadline, attachments.data(id, &file)).await {
                Ok(result) => result.unwrap_or_default(),
                Err(_) => break,
            }
        };
        if let Some(data) = data {
            output[index] = image(v2::ImageContent::new(data, media), &mut available);
        }
    }
    Ok(Update::ToolCallUpdate(call.content(output)))
}

fn omit_unchanged<T: Default + PartialEq>(field: &mut T, current: &T) {
    if *field == *current {
        *field = T::default();
    }
}

impl Tools {
    pub(in crate::gateway) fn approval(
        &mut self,
        token: &ClientRequest,
        approval: &Approval,
        turn_ids: bool,
    ) {
        self.sent_approvals();
        if let Some((turn, mut call)) = approval.subject_tool() {
            if turn_ids && !turn.is_empty() {
                call = call.meta(crate::lody::turn_meta_v2(turn));
            }
            let mut record = Record::new(&approval.branch_id, turn, &call, Origin::Approval);
            record.call = call;
            self.preparing.push((token.sent.clone(), record));
        }
    }

    fn sent_approvals(&mut self) {
        for (sent, r) in self.preparing.extract_if(.., |(s, _)| s.get().is_some()) {
            let id = r.call.tool_call_id.to_string();
            if sent.get() == Some(&true) && !self.finished.contains_key(&id) {
                self.records.entry(id).or_insert(r);
            }
        }
    }

    pub(super) fn interrupted(&self) -> Interrupted {
        Interrupted {
            calls: self
                .records
                .iter()
                .filter(|(_, r)| {
                    !matches!(r.history, History::Current) && r.task.is_none() && !terminal(&r.call)
                })
                .map(|(id, r)| (id.clone(), r.clone()))
                .collect(),
            incomplete: false,
        }
    }

    pub(in crate::gateway) fn background(
        &self,
        branch: &str,
        shown: &resume::Shown,
    ) -> Vec<v2::BackgroundWork> {
        self.records
            .values()
            .filter(|r| {
                r.running_in_background()
                    && (r.branch == branch || shown.card(&r.call.tool_call_id.0).is_some())
            })
            .map(|r| {
                v2::BackgroundWork::ToolCall(v2::BackgroundToolCall::new(
                    r.call.tool_call_id.clone(),
                ))
            })
            .collect()
    }

    pub(in crate::gateway) fn missing_background(
        &self,
        shown: &resume::Shown,
        list: &[v2::BackgroundWork],
    ) -> Vec<Record> {
        list.iter()
            .filter_map(|item| {
                let v2::BackgroundWork::ToolCall(t) = item else {
                    return None;
                };
                let id = t.tool_call_id.0.as_ref();
                if shown.card(id).is_some() {
                    return None;
                }
                self.records
                    .get(id)
                    .filter(|r| r.running_in_background())
                    .cloned()
            })
            .collect()
    }

    pub(in crate::gateway) fn begin_replay(&mut self) {
        self.replay = true;
    }

    pub(in crate::gateway) fn finish_replay(&mut self) -> Vec<Record> {
        self.replay = false;
        self.records.values().cloned().collect()
    }

    pub(in crate::gateway) fn begin_snapshot(&mut self) {
        self.snapshot = true;
    }

    pub(in crate::gateway) fn discard_snapshot_results(&mut self) {
        self.snapshot = false;
        self.exits.clear();
        let finished: Vec<_> = self
            .records
            .iter()
            .filter(|(_, r)| terminal(&r.call))
            .map(|(id, r)| (id.clone(), r.call.status.value().unwrap().clone()))
            .collect();
        for (id, status) in finished {
            self.finish(id, status);
        }
    }

    fn finish(&mut self, id: String, status: Status) {
        if let Some(r) = self.records.remove(&id)
            && let Some(task) = r.task
        {
            self.finished_tasks.insert((r.branch, task));
        }
        self.finished.insert(id, status);
    }

    fn pending_exec(&self, branch: &str) -> bool {
        self.records
            .values()
            .any(|r| r.branch == branch && r.unlinked_exec())
    }

    fn match_exit(&mut self, r: &mut Record) {
        if let Some(task) = &r.task
            && let Some((status, result)) = self.exits.remove(&(r.branch.clone(), task.clone()))
        {
            let patch = Call::new(r.call.tool_call_id.clone()).status(status);
            let output = render(&result.content, None, "[Loading image…]");
            r.call.apply_update(patch.content(output.content));
        }
    }

    fn merge(&mut self, id: String, record: Record) -> &mut Record {
        let current = self.records.entry(id).or_insert_with(|| record.clone());
        current.exited |= record.exited && current.sequence <= record.sequence;
        if !terminal(&current.call)
            && (record.sequence > current.sequence || terminal(&record.call))
        {
            current.call.apply_update(record.call);
            current.sequence = record.sequence;
            current.task = record.task.or(current.task.take());
        }
        current
    }

    pub(in crate::gateway) fn recover(&mut self, recovered: Interrupted) {
        for (id, mut found) in recovered.calls {
            if found.task.is_some() && !terminal(&found.call) {
                self.match_exit(&mut found);
            }
            let Some(r) = self
                .records
                .get_mut(&id)
                .filter(|r| r.task.is_none() && !terminal(&r.call))
            else {
                continue;
            };
            if terminal(&found.call) || found.task.is_some() {
                r.before_history = None;
                r.task = found.task;
                r.call = found.call;
                r.sequence = found.sequence;
                continue;
            }
            r.history = match (&r.history, recovered.incomplete) {
                (History::Ended(status), true) => History::Unread(Some(status.clone())),
                (History::Interrupted | History::Superseded, true) => History::Unread(None),
                (History::Unread(end), false) => {
                    end.clone().map_or(History::Interrupted, History::Ended)
                }
                _ => continue,
            };
        }
    }

    pub(in crate::gateway) fn adopt(&mut self, branch: &str, mut snapshot: Self) {
        self.sent_approvals();
        for (id, r) in &mut self.records {
            if r.branch == branch && r.task.is_some() && !terminal(&r.call) {
                snapshot.match_exit(r);
                if snapshot.exec_through.is_some_and(|cut| r.sequence <= cut)
                    && snapshot
                        .records
                        .get(id)
                        .is_none_or(|read| read.exited || read.task.is_none())
                {
                    r.exited = true;
                }
            }
        }
        for (id, mut r) in snapshot.records {
            if !self.finished.contains_key(&id)
                && (!terminal(&r.call) || self.records.contains_key(&id))
            {
                self.match_exit(&mut r);
                self.merge(id, r).deferred = false;
            }
        }
    }

    pub(in crate::gateway) fn release(&mut self) -> Vec<Update> {
        let mut updates = Vec::new();
        for r in self.records.values_mut() {
            if let Some(result) = r.before_history.take() {
                r.call.apply_update(*result);
                updates.push(Update::ToolCallUpdate(r.call.clone()));
            } else if std::mem::take(&mut r.deferred) && !terminal(&r.call) {
                updates.push(Update::ToolCallUpdate(r.call.clone()));
            }
        }
        updates
    }

    pub(in crate::gateway) fn first(
        &self,
        branch: &str,
        patch: &mut Call,
        shown: &resume::Shown,
    ) -> bool {
        let id = patch.tool_call_id.0.as_ref();
        let Some(r) = self.records.get(id) else {
            return !self.finished.contains_key(id);
        };
        if matches!(r.origin, Origin::Approval) {
            return true;
        }
        if (r.branch != branch || r.exited) && !(terminal(patch) && shown.tools.contains_key(id)) {
            return false;
        }
        let mut card = r.call.clone();
        if !terminal(patch) {
            card.content = Default::default();
        }
        if terminal(&card) && !terminal(patch) {
            card.status = MaybeUndefined::Value(Status::InProgress);
        }
        card.apply_update(patch.clone());
        *patch = card;
        true
    }

    pub(in crate::gateway) fn historical(
        &mut self,
        record: &mut Record,
        ancestor: bool,
        turn_ids: bool,
    ) -> Call {
        self.sent_approvals();
        let id = record.call.tool_call_id.0.as_ref();
        if let Some(status) = self.finished.get(id) {
            let mut call = Call::new(id.to_owned()).status(status.clone());
            if turn_ids && !record.turn.is_empty() {
                call = call.meta(crate::lody::turn_meta_v2(&record.turn));
            }
            return call;
        }
        if ancestor && !self.records.contains_key(id) {
            return record.call.clone().status(Status::Completed);
        }
        self.match_exit(record);
        record.call.clone()
    }

    pub(in crate::gateway) fn remember(&mut self, call: &Call) -> bool {
        self.sent_approvals();
        let Some(r) = self
            .records
            .get_mut(call.tool_call_id.0.as_ref())
            .filter(|r| !terminal(&r.call))
        else {
            return false;
        };
        r.before_history = None;
        r.call.apply_update(call.clone());
        true
    }

    pub(in crate::gateway) fn observe(&mut self, call: &Call, open: Option<Record>) {
        if terminal(call) {
            self.finish(
                call.tool_call_id.to_string(),
                call.status.value().unwrap().clone(),
            );
        } else if let Some(record) = open {
            self.merge(call.tool_call_id.to_string(), record);
        }
    }

    pub(super) fn disconnected(&mut self) {
        self.sent_approvals();
        for record in self.records.values_mut() {
            if record.task.is_none()
                && !terminal(&record.call)
                && matches!(record.history, History::Current)
            {
                record.history = History::Interrupted;
            }
        }
    }

    pub(in crate::gateway) fn reconcile(
        &mut self,
        branch: &str,
        turn: Option<&str>,
        shown: &resume::Shown,
        exit: resume::Exit,
        turn_ids: bool,
    ) -> Vec<Update> {
        self.sent_approvals();
        let mut updates = Vec::new();
        for (id, r) in &mut self.records {
            let current = r.branch == branch;
            if exit == resume::Exit::Replay && (!current || matches!(r.history, History::Current)) {
                continue;
            }
            let visible = shown.card(id);
            if r.task.is_none() && !terminal(&r.call) {
                let checked =
                    current && matches!(exit, resume::Exit::Settled | resume::Exit::Replay);
                let status = match &r.history {
                    History::Unread(_) if exit != resume::Exit::Close => continue,
                    _ if !checked && exit != resume::Exit::Close => None,
                    History::Ended(status) | History::Unread(Some(status)) => Some(status.clone()),
                    History::Superseded => Some(Status::Cancelled),
                    _ if exit == resume::Exit::Close => Some(Status::Cancelled),
                    History::Interrupted if turn != Some(&r.turn) => Some(Status::Cancelled),
                    _ => None,
                };
                if let Some(status) = status {
                    let patch = r.change(Call::new(id.clone()).status(status), false, turn_ids);
                    if visible.is_none() && matches!(r.origin, Origin::Approval) {
                        updates.extend(patch);
                        continue;
                    }
                } else if checked {
                    r.history = History::Current;
                }
            }
            if r.deferred || (r.exited && !terminal(&r.call)) {
                continue;
            }
            if !terminal(&r.call)
                && (exit == resume::Exit::Live && (current || visible.is_some())
                    || exit == resume::Exit::Switch && current && turn == Some(&r.turn))
            {
                updates.push(Update::ToolCallUpdate(r.call.clone()));
            } else if let Some((_, last)) = visible {
                let mut patch = r.call.clone();
                omit_unchanged(&mut patch.status, &last.status);
                if changed(&mut patch, last) {
                    updates.push(Update::ToolCallUpdate(patch));
                }
            } else if (current && (!terminal(&r.call) || exit == resume::Exit::Close))
                || terminal(&r.call) && shown.tools.contains_key(id)
            {
                updates.push(Update::ToolCallUpdate(r.call.clone()));
            }
        }
        updates
    }

    pub(super) fn finish_turn(
        &mut self,
        branch: &str,
        turn: &str,
        outcome: &TurnOutcome,
        turn_ids: bool,
    ) -> Vec<Update> {
        self.sent_approvals();
        let mut updates = Vec::new();
        for r in self.records.values_mut() {
            if terminal(&r.call) || r.task.is_some() || r.branch != branch || r.turn != turn {
                continue;
            }
            match &mut r.history {
                History::Current => {}
                History::Interrupted | History::Superseded => {
                    r.history = History::Ended(unfinished_status(outcome));
                    continue;
                }
                History::Unread(end) => {
                    *end = Some(unfinished_status(outcome));
                    continue;
                }
                History::Ended(_) => continue,
            }
            let call = r.before_history.take().map_or_else(
                || Call::new(r.call.tool_call_id.clone()).status(unfinished_status(outcome)),
                |call| *call,
            );
            updates.extend(r.change(call, self.replay, turn_ids));
        }
        if !self.snapshot && !self.pending_exec(branch) {
            self.exits.retain(|(b, _), _| b != branch);
        }
        updates
    }

    pub(in crate::gateway) fn has_input(&self, branch: &str, task: &PendingExec) -> bool {
        self.records
            .get(&tool_id(branch, &task.request_id, &task.call_id))
            .is_some_and(|r| r.call.raw_input.is_value())
    }

    pub(in crate::gateway) fn sync(
        &mut self,
        branch: &str,
        tasks: &[PendingExec],
        through: u64,
        turn_ids: bool,
    ) -> Vec<Update> {
        if self.snapshot {
            self.exec_through = Some(through);
            let pending: HashSet<_> = tasks.iter().map(|t| &t.task_id).collect();
            for r in self.records.values_mut() {
                r.exited |= r.task.as_ref().is_some_and(|id| !pending.contains(id));
            }
        }
        let mut updates = Vec::new();
        for t in tasks {
            let id = tool_id(branch, &t.request_id, &t.call_id);
            if self.finished.contains_key(&id) {
                continue;
            }
            let mut call = Call::new(id.clone()).status(Status::InProgress);
            if !self.records.contains_key(&id) {
                call = call.title(t.description.clone()).kind(ToolKind::Execute);
            }
            if turn_ids && !t.turn_id.is_empty() {
                call = call.meta(crate::lody::turn_meta_v2(&t.turn_id));
            }
            let r = self.records.entry(id.clone()).or_insert_with(|| {
                Record::new(branch, &t.turn_id, &call, Origin::Event(t.sequence))
            });
            if !terminal(&r.call) && r.task.is_none() {
                r.task = Some(t.task_id.clone());
                r.sequence = r.sequence.max(t.sequence);
                r.call.apply_update(call.clone());
                updates.push(Update::ToolCallUpdate(call));
            }
        }
        updates
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "explicit per-event projection inputs"
    )]
    pub(in crate::gateway) fn event(
        &mut self,
        current: &str,
        cwd: &str,
        event: &EventContent,
        sequence: u64,
        view: View<'_>,
        images: &mut Vec<(String, ImageRead)>,
        turn_ids: bool,
    ) -> Vec<Update> {
        self.sent_approvals();
        let mut updates = Vec::new();
        let branch = match view {
            View::Current => current,
            View::Recovering => match event {
                EventContent::ToolResult(_)
                | EventContent::ExecStarted(_)
                | EventContent::ExecEnded(_) => current,
                _ => return updates,
            },
            View::Tracked(source) | View::Switching(source) => source,
        };
        let id = |request: &str, call: &str| tool_id(branch, request, call);
        let call = |request: &str, c: &ToolCallView| {
            describe(
                id(request, &c.id),
                Path::new(cwd),
                &c.name,
                Value::Object(c.input.clone()),
                c.mcp.as_ref(),
            )
        };

        let ending = match event {
            EventContent::ExecEnded(d) => self
                .records
                .iter()
                .find(|(_, r)| r.branch == branch && r.task.as_ref() == Some(&d.task_id))
                .map(|(id, r)| (id.clone(), r.turn.clone())),
            _ => None,
        };
        let mut apply = |turn: &str, mut patch: Call, result: Option<&ToolResult>| {
            let key = patch.tool_call_id.to_string();
            if self.finished.contains_key(&key)
                || view != View::Current && !self.records.contains_key(&key)
            {
                return;
            }
            let r = self
                .records
                .entry(key.clone())
                .or_insert_with(|| Record::new(branch, turn, &patch, Origin::Event(sequence)));
            if terminal(&r.call) {
                return;
            }
            if sequence != 0 && r.sequence >= sequence {
                if !patch.raw_input.is_value() || r.call.raw_input.is_value() {
                    return;
                }
                patch.status = Default::default();
            }
            if matches!(event, EventContent::ToolUseStart(_)) && r.call.name.is_value() {
                return;
            }

            if let EventContent::ExecStarted(start) = event {
                r.deferred = matches!(view, View::Switching(_)) && r.task.is_none();
                r.task = Some(start.task_id.clone());
                if r.call.name.is_value() {
                    patch.title = Default::default();
                    patch.kind = Default::default();
                }
            } else if matches!(event, EventContent::ToolResult(_)) {
                if r.unlinked_exec()
                    && patch.status.value() == Some(&Status::Completed)
                    && let Some(data) = result.and_then(|r| r.structured_content.as_ref())
                    && data.get("type").and_then(Value::as_str) == Some("running")
                    && let Some(task) = data.get("taskId").and_then(Value::as_str)
                {
                    r.task = Some(task.to_owned());
                    r.deferred = matches!(view, View::Switching(_));
                }
                if r.task.is_some() {
                    patch = patch.status(Status::InProgress);
                }
            }
            let exit = r
                .task
                .as_ref()
                .and_then(|task| self.exits.remove(&(r.branch.clone(), task.clone())));
            let result = if let Some((status, result)) = &exit {
                patch = patch.status(status.clone());
                Some(result)
            } else {
                result
            };
            if let Some(result) = result {
                let diff = if matches!(event, EventContent::ToolResult(_))
                    && patch.status.value() == Some(&Status::Completed)
                    && matches!(
                        r.call.name.value().map(String::as_str),
                        Some("write" | "edit")
                    ) {
                    result
                        .structured_content
                        .as_ref()
                        .and_then(|data| file_diff(data.get("fileChange")?))
                } else {
                    None
                };
                let missing = if terminal(&patch) {
                    UNAVAILABLE_IMAGE
                } else {
                    "[Loading image…]"
                };
                let output = render(&result.content, diff, missing);
                if terminal(&patch) && !output.files.is_empty() {
                    if turn_ids && !r.turn.is_empty() {
                        patch = patch.meta(crate::lody::turn_meta_v2(&r.turn));
                    }
                    r.sequence = r.sequence.max(sequence);
                    r.before_history = None;
                    r.call.apply_update(patch.clone());
                    let call = if self.replay { r.call.clone() } else { patch };
                    r.call = r.call.clone().content(output.content.clone());
                    images.push((
                        key,
                        ImageRead::Tool {
                            call: Box::new(call),
                            output,
                            deadline: tokio::time::Instant::now() + IMAGE_READ_LIMIT,
                            foreground: (view == View::Current && r.task.is_none())
                                .then(|| turn.to_owned()),
                        },
                    ));
                    return;
                }
                patch = patch.content(output.content);
            }
            if view == View::Recovering
                && r.unlinked_exec()
                && patch.status.value() == Some(&Status::Completed)
            {
                r.before_history = Some(Box::new(patch));
                return;
            }
            if r.task.is_some() || terminal(&patch) {
                r.before_history = None;
            }
            r.sequence = r.sequence.max(sequence);
            if let Some(update) = r.change(patch, self.replay, turn_ids)
                && (!r.deferred || terminal(&r.call))
            {
                updates.push(update);
            }
        };
        match event {
            EventContent::TurnStart(d) if matches!(view, View::Tracked(_) | View::Switching(_)) => {
                for r in self.records.values_mut().filter(|r| {
                    r.branch == branch
                        && r.turn != d.turn_id
                        && r.sequence < sequence
                        && matches!(r.history, History::Interrupted)
                        && r.task.is_none()
                        && !terminal(&r.call)
                }) {
                    r.history = History::Superseded;
                }
            }
            EventContent::TurnEnd(d) => {
                return self.finish_turn(branch, &d.turn_id, &d.outcome, turn_ids);
            }
            EventContent::ToolUseStart(d) => apply(
                &d.turn_id,
                describe(
                    id(&d.request_id, &d.call_id),
                    Path::new(cwd),
                    &d.name,
                    Value::Null,
                    d.mcp.as_ref(),
                ),
                None,
            ),
            EventContent::ToolUse(d) => apply(&d.turn_id, call(&d.request_id, &d.call), None),
            EventContent::ToolCall(d) => {
                for item in &d.calls {
                    apply(&d.turn_id, call(&d.request_id, item), None);
                }
            }
            EventContent::ToolStart(d) => apply(
                &d.turn_id,
                Call::new(id(&d.request_id, &d.call_id)).status(Status::InProgress),
                None,
            ),
            EventContent::ToolCompleted(d) => apply(
                &d.turn_id,
                Call::new(id(&d.request_id, &d.call_id)).status(Status::InProgress),
                Some(&d.result),
            ),
            EventContent::ToolResult(d) => {
                for item in &d.results {
                    let status = if item.result.is_error == Some(true) {
                        Status::Failed
                    } else {
                        Status::Completed
                    };
                    apply(
                        &d.turn_id,
                        Call::new(id(&d.request_id, &item.call_id)).status(status),
                        Some(&item.result),
                    );
                }
            }
            EventContent::ExecStarted(d) => apply(
                &d.turn_id,
                Call::new(id(&d.request_id, &d.call_id))
                    .status(Status::InProgress)
                    .title(d.description.clone())
                    .kind(ToolKind::Execute),
                None,
            ),
            EventContent::ExecEnded(d) => {
                let status = match d.status {
                    ExecStatus::Completed => Status::Completed,
                    ExecStatus::Failed => Status::Failed,
                    ExecStatus::Cancelled => Status::Cancelled,
                };
                if let Some((id, turn)) = ending {
                    apply(&turn, Call::new(id).status(status), Some(&d.result));
                } else if self.snapshot || self.pending_exec(branch) {
                    let task = (branch.to_owned(), d.task_id.clone());
                    if !self.finished_tasks.contains(&task) {
                        self.exits.insert(task, (status, d.result.clone()));
                    }
                }
            }
            _ => {}
        }
        updates
    }
}

impl Record {
    fn running_in_background(&self) -> bool {
        self.task.is_some() && !self.exited && !self.deferred && !terminal(&self.call)
    }

    fn unlinked_exec(&self) -> bool {
        self.task.is_none()
            && !terminal(&self.call)
            && self.call.name.value().is_some_and(|n| n == "exec")
    }

    fn new(branch: &str, turn: &str, call: &Call, origin: Origin) -> Self {
        Self {
            call: Call::new(call.tool_call_id.clone()),
            branch: branch.into(),
            turn: turn.into(),
            task: None,
            sequence: 0,
            origin,
            exited: false,
            deferred: false,
            before_history: None,
            history: History::Current,
        }
    }
    fn change(&mut self, mut patch: Call, replay: bool, turn_ids: bool) -> Option<Update> {
        let current = &mut self.call;
        if patch.status.value() == Some(&Status::Pending) && current.status.is_value()
            || patch.status == current.status
        {
            patch.status = Default::default();
        }
        if replay {
            current.apply_update(patch);
            if turn_ids && !self.turn.is_empty() && current.meta.is_undefined() {
                current.meta = MaybeUndefined::Value(crate::lody::turn_meta_v2(&self.turn));
            }
            return terminal(current).then(|| Update::ToolCallUpdate(current.clone()));
        }
        if !changed(&mut patch, current) {
            return None;
        }
        if turn_ids && !self.turn.is_empty() {
            patch = patch.meta(crate::lody::turn_meta_v2(&self.turn));
        }
        current.apply_update(patch.clone());
        Some(Update::ToolCallUpdate(patch))
    }
}

fn changed(patch: &mut Call, current: &Call) -> bool {
    omit_unchanged(&mut patch.name, &current.name);
    omit_unchanged(&mut patch.title, &current.title);
    omit_unchanged(&mut patch.kind, &current.kind);
    omit_unchanged(&mut patch.locations, &current.locations);
    omit_unchanged(&mut patch.raw_input, &current.raw_input);
    omit_unchanged(&mut patch.content, &current.content);
    let mut empty = Call::new(patch.tool_call_id.clone());
    empty.meta = patch.meta.clone();
    *patch != empty
}
