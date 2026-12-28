use super::*;
use crate::projection::{presentation, preview, tool_id};
use dim_agent_types::{ExecStatus, McpToolIdentity, PendingExec, ToolContent, ToolContentBlock};
use std::collections::BTreeMap;
use v2::{SessionUpdate as Update, ToolCallStatus as Status, ToolCallUpdate as Call, ToolKind};

#[derive(Default, PartialEq)]
enum View {
    #[default]
    Live,
    Following,
    Replay,
}

#[derive(Default)]
pub(in crate::gateway) struct Tools {
    view: View,
    open: BTreeMap<String, Call>,
    settled: HashSet<String>,
    pub(super) background: BTreeMap<String, String>,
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

fn visible(
    block: &ToolContentBlock,
    missing: &str,
    available: &mut usize,
) -> Option<v2::ToolCallContent> {
    match block {
        ToolContentBlock::Text { text: value } => {
            Some(text(preview(&ToolContent::Text(value.clone()))))
        }
        ToolContentBlock::Image { source } => match &source.data {
            Some(data) => Some(image(
                v2::ImageContent::new(data, &source.media_type),
                available,
            )),
            None if source.file_id.is_some() => Some(text(missing)),
            None => None,
        },
    }
}

fn visible_blocks(blocks: &[ToolContentBlock], missing: &str) -> Vec<v2::ToolCallContent> {
    let mut available = IMAGE_BUDGET;
    blocks
        .iter()
        .filter_map(|b| visible(b, missing, &mut available))
        .collect()
}

fn content(result: &ToolContent) -> Vec<v2::ToolCallContent> {
    match result {
        ToolContent::Text(_) => vec![text(preview(result))],
        ToolContent::Blocks(blocks) => visible_blocks(blocks, "[Loading image…]"),
    }
}

impl ImageRead {
    pub(in crate::gateway) fn interrupted(self) -> Option<Update> {
        let Self::Tool(call, blocks) = self else {
            return None;
        };
        let output = visible_blocks(&blocks, UNAVAILABLE_IMAGE);
        Some(Update::ToolCallUpdate((*call).content(output)))
    }
}

pub(super) async fn loaded_result(
    rpc: &Rpc,
    id: &str,
    call: Call,
    blocks: Vec<ToolContentBlock>,
) -> Update {
    let mut available = IMAGE_BUDGET;
    let mut files = Vec::new();
    let mut output = Vec::with_capacity(blocks.len());
    for block in blocks {
        match block {
            ToolContentBlock::Image {
                source:
                    dim_agent_types::ImageSource {
                        file_id: Some(file),
                        media_type,
                        ..
                    },
            } => {
                files.push((output.len(), file, media_type));
                output.push(text(OVERSIZED_IMAGE));
            }
            block => output.extend(visible(&block, UNAVAILABLE_IMAGE, &mut available)),
        }
    }
    let fallback = Update::ToolCallUpdate(call.clone().content(output.clone()));
    let overhead = serde_json::to_vec(&v2::UpdateSessionNotification::new(id, fallback))
        .expect("tool update is JSON")
        .len()
        + resume::UPDATE_OVERHEAD_BYTES;
    available = available.min(crate::FRAME_LIMIT.saturating_sub(overhead));
    for (index, file, media) in files {
        output[index] = match image_data(rpc, id, &file).await {
            Ok(data) => image(v2::ImageContent::new(data, media), &mut available),
            Err(_) => text(UNAVAILABLE_IMAGE),
        };
    }
    Update::ToolCallUpdate(call.content(output))
}

fn omit_unchanged<T: Default + PartialEq>(field: &mut T, current: &T) {
    if *field == *current {
        *field = T::default();
    }
}

impl Tools {
    pub(in crate::gateway) fn is_empty(&self) -> bool {
        self.open.is_empty()
    }

    pub(super) fn follow(mut self) -> Self {
        self.settled = HashSet::new();
        self.view = View::Following;
        self
    }

    pub(in crate::gateway) fn hand_over(&mut self, current: &Self) {
        self.open.retain(|id, _| !current.open.contains_key(id));
        self.background.retain(|_, id| self.open.contains_key(id));
    }

    fn ignores(&self, id: &str) -> bool {
        self.settled.contains(id) || self.view == View::Following && !self.open.contains_key(id)
    }

    pub(in crate::gateway) fn current(&self) -> Vec<Update> {
        self.open
            .values()
            .cloned()
            .map(Update::ToolCallUpdate)
            .collect()
    }

    pub(in crate::gateway) fn begin_replay(&mut self) {
        self.view = View::Replay;
    }

    pub(in crate::gateway) fn replayed(&mut self, id: &str) -> bool {
        if self.settled.contains(id) {
            return true;
        }
        if self.background.values().any(|call| call == id) || self.open.remove(id).is_none() {
            return false;
        }
        self.settled.insert(id.to_owned())
    }

    pub(in crate::gateway) fn finish_replay(&mut self) -> Vec<Update> {
        self.view = View::Live;
        self.current()
    }

    pub(super) fn leave(self) -> Vec<Update> {
        self.open
            .into_values()
            .map(|call| Update::ToolCallUpdate(call.status(Status::Completed)))
            .collect()
    }

    pub(super) fn finish_turn(&mut self, outcome: &TurnOutcome) -> Vec<Update> {
        let status = match outcome {
            TurnOutcome::Failed { .. } => Status::Failed,
            TurnOutcome::Cancelled { .. } | TurnOutcome::Completed { .. } => Status::Cancelled,
        };
        self.finish_foreground(status)
    }

    pub(super) fn finish_foreground(&mut self, status: Status) -> Vec<Update> {
        let mut updates = Vec::new();
        self.open.retain(|id, current| {
            if self.background.values().any(|call| call == id) {
                return true;
            }
            self.settled.insert(id.clone());
            let call = if self.view == View::Replay {
                current.clone()
            } else {
                Call::new(id.clone())
            };
            updates.push(Update::ToolCallUpdate(call.status(status.clone())));
            false
        });
        updates
    }

    fn change(&mut self, mut patch: Call) -> Option<Update> {
        let id = patch.tool_call_id.to_string();
        if self.ignores(&id) {
            return None;
        }
        let current = self
            .open
            .entry(id)
            .or_insert_with(|| Call::new(patch.tool_call_id.clone()));
        if patch.status.value() == Some(&Status::Pending) && current.status.is_value()
            || patch.status == current.status
        {
            patch.status = Default::default();
        }
        if self.view == View::Replay {
            current.apply_update(patch);
            return None;
        }
        omit_unchanged(&mut patch.name, &current.name);
        omit_unchanged(&mut patch.title, &current.title);
        omit_unchanged(&mut patch.kind, &current.kind);
        omit_unchanged(&mut patch.locations, &current.locations);
        omit_unchanged(&mut patch.raw_input, &current.raw_input);
        omit_unchanged(&mut patch.content, &current.content);
        if patch == Call::new(patch.tool_call_id.clone()) {
            return None;
        }
        current.apply_update(patch.clone());
        Some(Update::ToolCallUpdate(patch))
    }

    fn result(
        &mut self,
        id: String,
        status: Status,
        result: &ToolContent,
        images: &mut Vec<(String, ImageRead)>,
    ) -> Option<Update> {
        if status == Status::InProgress || self.background.values().any(|call| *call == id) {
            return self.change(
                Call::new(id)
                    .status(Status::InProgress)
                    .content(content(result)),
            );
        }
        if self.ignores(&id) {
            return None;
        }
        self.settled.insert(id.clone());
        let call = self
            .open
            .remove(&id)
            .filter(|_| self.view == View::Replay)
            .unwrap_or_else(|| Call::new(id.clone()))
            .status(status);
        if let ToolContent::Blocks(blocks) = result
            && blocks.iter().any(|block| {
                matches!(block,
                ToolContentBlock::Image { source } if source.file_id.is_some())
            })
        {
            images.push((id, ImageRead::Tool(Box::new(call), blocks.clone())));
            return None;
        }
        Some(Update::ToolCallUpdate(call.content(content(result))))
    }

    fn detach(&mut self, task: &str, id: String, title: &str) -> Option<Update> {
        if self.ignores(&id) {
            return None;
        }
        self.background.insert(task.into(), id.clone());
        let mut update = Call::new(id.clone()).status(Status::InProgress);
        if !self.open.contains_key(&id) {
            update = update.title(title.to_owned()).kind(ToolKind::Execute);
        }
        self.change(update)
    }

    pub(in crate::gateway) fn has_input(&self, branch: &str, task: &PendingExec) -> bool {
        self.open
            .get(&tool_id(branch, &task.request_id, &task.call_id))
            .is_some_and(|call| call.raw_input.is_value())
    }

    pub(in crate::gateway) fn sync(&mut self, branch: &str, tasks: &[PendingExec]) -> Vec<Update> {
        let mut updates = Vec::new();
        self.background.clear();
        for task in tasks {
            let id = tool_id(branch, &task.request_id, &task.call_id);
            updates.extend(self.detach(&task.task_id, id, &task.description));
        }
        updates
    }

    pub(in crate::gateway) fn switch_result(
        &mut self,
        branch: &str,
        cwd: &str,
        event: &mut EventContent,
        images: &mut Vec<(String, ImageRead)>,
    ) -> Vec<Update> {
        match event {
            EventContent::ExecStarted(d) => {
                let id = tool_id(branch, &d.request_id, &d.call_id);
                if self.open.contains_key(&id) {
                    self.background.insert(d.task_id.clone(), id);
                }
                return Vec::new();
            }
            EventContent::ToolResult(d) => d.results.retain(|item| {
                let id = tool_id(branch, &d.request_id, &item.call_id);
                self.open.contains_key(&id) && !self.background.values().any(|call| *call == id)
            }),
            EventContent::ExecEnded(_) => {}
            _ => return Vec::new(),
        }
        self.event(branch, cwd, event, images)
    }

    pub(in crate::gateway) fn event(
        &mut self,
        branch: &str,
        cwd: &str,
        event: &EventContent,
        images: &mut Vec<(String, ImageRead)>,
    ) -> Vec<Update> {
        let mut updates = Vec::new();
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
        match event {
            EventContent::TurnEnd(d) => return self.finish_turn(&d.outcome),
            EventContent::ToolUseStart(d) => {
                let key = id(&d.request_id, &d.call_id);
                if self
                    .open
                    .get(&key)
                    .is_none_or(|call| call.name.is_undefined())
                {
                    updates.extend(self.change(describe(
                        key,
                        Path::new(cwd),
                        &d.name,
                        Value::Null,
                        d.mcp.as_ref(),
                    )));
                }
            }
            EventContent::ToolUse(d) => updates.extend(self.change(call(&d.request_id, &d.call))),
            EventContent::ToolCall(d) => {
                for item in &d.calls {
                    updates.extend(self.change(call(&d.request_id, item)));
                }
            }
            EventContent::ToolStart(d) => updates.extend(
                self.change(Call::new(id(&d.request_id, &d.call_id)).status(Status::InProgress)),
            ),
            EventContent::ToolCompleted(d) => updates.extend(self.result(
                id(&d.request_id, &d.call_id),
                Status::InProgress,
                &d.result.content,
                images,
            )),
            EventContent::ToolResult(d) => {
                for item in &d.results {
                    let status = if item.result.is_error == Some(true) {
                        Status::Failed
                    } else {
                        Status::Completed
                    };
                    updates.extend(self.result(
                        id(&d.request_id, &item.call_id),
                        status,
                        &item.result.content,
                        images,
                    ));
                }
            }
            EventContent::ExecStarted(d) => updates.extend(self.detach(
                &d.task_id,
                id(&d.request_id, &d.call_id),
                &d.description,
            )),
            EventContent::ExecEnded(d) => {
                if let Some(id) = self.background.remove(&d.task_id) {
                    let status = match d.status {
                        ExecStatus::Completed => Status::Completed,
                        ExecStatus::Failed => Status::Failed,
                        ExecStatus::Cancelled => Status::Cancelled,
                    };
                    updates.extend(self.result(id, status, &d.result.content, images));
                }
            }
            _ => {}
        }
        updates
    }
}
