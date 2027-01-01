use super::*;
use EventContent::ToolCall as Batch;
use EventContent::{ToolCompleted, ToolResult, ToolStart, ToolUse, ToolUseStart, TurnStart};
use acp::SessionUpdate::{ToolCall, ToolCallUpdate};

#[derive(Clone, Copy, PartialOrd, Ord, PartialEq, Eq)]
pub(super) enum Declaration {
    Placeholder,
    Name,
    Full,
}

pub(super) enum ToolSource {
    Model(u64, Declaration),
    Progress(u64, String),
    Result(u64),
    Other,
}

impl ToolSource {
    pub(super) fn of(event: &Event, offset: u64) -> Self {
        let position = offset + event.sequence;
        match &event.content {
            ToolResult(_) => Self::Result(position),
            ToolUseStart(_) => Self::Model(position, Declaration::Name),
            ToolUse(_) | Batch(_) => Self::Model(position, Declaration::Full),
            ToolStart(data) => Self::Progress(position, data.call_id.clone()),
            ToolCompleted(data) => Self::Progress(position, data.call_id.clone()),
            _ => Self::Other,
        }
    }
}

pub(super) struct Card {
    position: Option<u64>,
    declaration: Declaration,
}

pub(super) type ShownTools = HashMap<acp::ToolCallId, Card>;

pub(super) enum Delivery<'a> {
    Load(&'a mut ShownTools),
    Page,
    CatchUp,
    Live,
}

impl Gateway {
    pub(super) async fn send_step(
        &mut self,
        id: &str,
        update: acp::SessionUpdate,
        source: ToolSource,
        delivery: Delivery<'_>,
    ) -> Result<(), Error> {
        let update = ReplayReader {
            rpc: &self.rpc,
            static_read: None,
        }
        .attach_update(id, update)
        .await?;
        let live = matches!(delivery, Delivery::Live);
        let (tools, projection) = match delivery {
            Delivery::Load(tools) => (tools, None),
            _ => {
                let Some(Slot::Ready(s)) = self.sessions.get_mut(id) else {
                    unreachable!()
                };
                (
                    &mut s.chain.as_mut().expect("v1 history").1,
                    (!matches!(delivery, Delivery::Page)).then_some(&s.projection),
                )
            }
        };
        let Some((update, record)) = prepare_step(tools, projection, source, update) else {
            return Ok(());
        };
        let params = crate::projection::notification(id, update);
        if !live {
            self.outbox.wait_for_room("session/update", &params).await?;
        }
        self.outbox.notify(&self.cx, "session/update", params)?;
        if let Some((key, card)) = record {
            tools.insert(key, card);
        }
        Ok(())
    }
}

pub(super) struct Budget {
    pub deadline: tokio::time::Instant,
    pub remaining: usize,
}

pub(super) async fn restore_calls(
    context: &PageContext<'_>,
    branch: &str,
    mut before: u64,
    through: u64,
    events: &mut Vec<Event>,
    budget: &mut Budget,
) -> Result<(), Error> {
    let mut missing = HashSet::new();
    let key = |request: &str, call: &str| (request.to_owned(), call.to_owned());
    for event in events.iter().rev() {
        match &event.content {
            ToolResult(result) => missing.extend(
                result
                    .results
                    .iter()
                    .map(|call| key(&result.request_id, &call.call_id)),
            ),
            ToolUseStart(start) => {
                missing.remove(&key(&start.request_id, &start.call_id));
            }
            ToolUse(usage) => {
                missing.remove(&key(&usage.request_id, &usage.call.id));
            }
            Batch(batch) => {
                for call in &batch.calls {
                    missing.remove(&key(&batch.request_id, &call.id));
                }
            }
            TurnStart(_) => missing.clear(),
            _ => {}
        }
    }
    let mut calls = Vec::new();
    'pages: while !missing.is_empty()
        && before > 1
        && budget.remaining > 0
        && tokio::time::Instant::now() < budget.deadline
    {
        budget.remaining -= 1;
        let mut window = Window::earlier(before, through);
        let limit = Some(EARLIER_ENTRIES_LIMIT);
        let read = history_page(context, branch, &mut window, true, limit);
        match tokio::time::timeout_at(budget.deadline, read).await {
            Ok(Ok(_)) => {}
            Ok(Err(error)) if !degradable(&error) => return Err(error),
            _ => break,
        }
        for mut event in window.take().into_iter().rev() {
            let mut keep = |request: &str, call: &str| missing.remove(&key(request, call));
            let matched = match &mut event.content {
                TurnStart(_) => break 'pages,
                ToolUseStart(data) => keep(&data.request_id, &data.call_id),
                ToolUse(data) => keep(&data.request_id, &data.call.id),
                Batch(data) => {
                    data.calls.retain(|call| keep(&data.request_id, &call.id));
                    !data.calls.is_empty()
                }
                _ => false,
            };
            if matched {
                calls.push(event);
            }
            if missing.is_empty() {
                break 'pages;
            }
        }
        before = window.before.unwrap_or(1);
    }
    events.splice(..0, calls.into_iter().rev());
    Ok(())
}

pub(super) fn prepare_step(
    tools: &ShownTools,
    projection: Option<&Projection>,
    source: ToolSource,
    mut update: acp::SessionUpdate,
) -> Option<(acp::SessionUpdate, Option<(acp::ToolCallId, Card)>)> {
    let key = match &update {
        _ if matches!(source, ToolSource::Other) => None,
        ToolCall(call) => Some(call.tool_call_id.clone()),
        ToolCallUpdate(call) => Some(call.tool_call_id.clone()),
        _ => None,
    };
    let mut record = None;
    if let Some(key) = key {
        let (position, mut declaration) = match &source {
            ToolSource::Model(position, level) => (Some(*position), *level),
            ToolSource::Result(_) if matches!(update, ToolCall(_)) => {
                (None, Declaration::Placeholder)
            }
            ToolSource::Progress(position, _) | ToolSource::Result(position) => {
                (Some(*position), Declaration::Placeholder)
            }
            ToolSource::Other => unreachable!(),
        };
        let mut card = Card {
            position,
            declaration,
        };
        if let Some(previous) = tools.get(&key) {
            let older = position <= previous.position;
            if older && declaration <= previous.declaration {
                return None;
            }
            card.position = previous.position.max(position);
            card.declaration = previous.declaration;
            let mut patch = match update {
                ToolCall(call) => acp::ToolCallUpdate::from(call),
                ToolCallUpdate(call) => call,
                _ => unreachable!(),
            };
            if older {
                patch.fields.status = None;
                patch.fields.content = None;
                patch.fields.locations = None;
            }
            update = ToolCallUpdate(patch);
        } else if let ToolCallUpdate(patch) = update {
            let mut call =
                if let Some((call, placeholder)) = projection.and_then(|p| p.tool_header(&key)) {
                    if call.raw_input.as_ref().is_some_and(Value::is_object) {
                        declaration = Declaration::Full;
                    } else if !placeholder {
                        declaration = Declaration::Name;
                    }
                    call
                } else {
                    let id = match source {
                        ToolSource::Progress(_, id) => id,
                        _ => key.to_string(),
                    };
                    acp::ToolCall::new(key.clone(), id.clone())
                        .name(id)
                        .raw_input(Value::Null)
                };
            call.meta = patch.meta;
            call.update(patch.fields);
            update = ToolCall(call);
        }
        card.declaration = card.declaration.max(declaration);
        record = Some((key, card));
    }
    Some((update, record))
}
