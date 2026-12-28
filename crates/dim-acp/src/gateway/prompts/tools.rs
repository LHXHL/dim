use super::*;
use crate::projection::{presentation, preview, tool_id};
use dim_agent_types::{
    ExecStatus, McpToolIdentity, PendingExec, ToolContent, ToolContentBlock, ToolResult,
};
use std::collections::BTreeMap;
use v2::{SessionUpdate as Update, ToolCallStatus as Status, ToolCallUpdate as Call, ToolKind};

#[derive(Default)]
pub(in crate::gateway) struct Tools {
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

fn content(result: &ToolContent) -> Vec<v2::ToolCallContent> {
    let text = |text: String| v2::ToolCallContent::from(Block::Text(v2::TextContent::new(text)));
    match result {
        ToolContent::Text(_) => vec![text(preview(result))],
        ToolContent::Blocks(blocks) => blocks
            .iter()
            .filter_map(|block| match block {
                ToolContentBlock::Text { text: value } => {
                    Some(text(preview(&ToolContent::Text(value.clone()))))
                }
                ToolContentBlock::Image { source } => match &source.data {
                    Some(data) => {
                        Some(Block::Image(v2::ImageContent::new(data, &source.media_type)).into())
                    }
                    None if source.file_id.is_some() => Some(text("[Loading image…]".into())),
                    None => None,
                },
            })
            .collect(),
    }
}

fn omit_unchanged<T: Default + PartialEq>(field: &mut T, current: &T) {
    if *field == *current {
        *field = T::default();
    }
}

impl Tools {
    pub(in crate::gateway) fn current(&self) -> Vec<Update> {
        self.open
            .values()
            .cloned()
            .map(Update::ToolCallUpdate)
            .collect()
    }

    pub(super) fn leave(self) -> Vec<Update> {
        self.open
            .into_keys()
            .map(|id| Update::ToolCallUpdate(Call::new(id).status(Status::Cancelled)))
            .collect()
    }

    fn change(&mut self, mut patch: Call) -> Option<Update> {
        let id = patch.tool_call_id.to_string();
        if self.settled.contains(&id) {
            return None;
        }
        if matches!(
            patch.status.value(),
            Some(Status::Completed | Status::Failed | Status::Cancelled)
        ) {
            self.open.remove(&id);
            self.settled.insert(id);
        } else {
            let current = self
                .open
                .entry(id)
                .or_insert_with(|| Call::new(patch.tool_call_id.clone()));
            if patch.status.value() == Some(&Status::Pending) && current.status.is_value()
                || patch.status == current.status
            {
                patch.status = Default::default();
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
        }
        Some(Update::ToolCallUpdate(patch))
    }

    fn result(&mut self, id: String, result: &ToolResult, final_result: bool) -> Option<Update> {
        let status = if !final_result || self.background.values().any(|call| *call == id) {
            Status::InProgress
        } else if result.is_error == Some(true) {
            Status::Failed
        } else {
            Status::Completed
        };
        self.change(
            Call::new(id)
                .status(status)
                .content(content(&result.content)),
        )
    }

    fn detach(&mut self, task: &str, id: String, title: &str) -> Option<Update> {
        self.background.insert(task.into(), id.clone());
        let mut update = Call::new(id.clone()).status(Status::InProgress);
        if !self.open.contains_key(&id) {
            update = update.title(title.to_owned()).kind(ToolKind::Execute);
        }
        self.change(update)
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

    pub(in crate::gateway) fn event(
        &mut self,
        branch: &str,
        cwd: &str,
        event: &EventContent,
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
            EventContent::ToolUseStart(d) => {
                let key = id(&d.request_id, &d.call_id);
                if !self.open.contains_key(&key) {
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
            EventContent::ToolCompleted(d) => {
                updates.extend(self.result(id(&d.request_id, &d.call_id), &d.result, false))
            }
            EventContent::ToolResult(d) => {
                for item in &d.results {
                    updates.extend(self.result(
                        id(&d.request_id, &item.call_id),
                        &item.result,
                        true,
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
                    updates.extend(
                        self.change(
                            Call::new(id)
                                .status(status)
                                .content(content(&d.result.content)),
                        ),
                    );
                }
            }
            _ => {}
        }
        updates
    }
}
