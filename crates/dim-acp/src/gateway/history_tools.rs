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
    Model(Declaration),
    Progress(String),
    Result,
    Other,
}

impl ToolSource {
    pub(super) fn of(event: &Event) -> Self {
        match &event.content {
            ToolResult(_) => Self::Result,
            ToolUseStart(_) => Self::Model(Declaration::Name),
            ToolUse(_) | Batch(_) => Self::Model(Declaration::Full),
            ToolStart(data) => Self::Progress(data.call_id.clone()),
            ToolCompleted(data) => Self::Progress(data.call_id.clone()),
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Copy)]
struct Card {
    pass: u64,
    page: u64,
    declaration: Declaration,
}

#[derive(Default)]
pub(super) struct ShownTools {
    through: u64,
    low: u64,
    page: u64,
    pass: u64,
    cards: HashMap<acp::ToolCallId, Card>,
}

impl ShownTools {
    fn position(&mut self, through: u64, before: Option<u64>) {
        self.through = through;
        self.page += 1;
        self.low = before.unwrap_or(1);
    }

    pub(super) fn resume(&mut self, through: u64, before: Option<u64>, same_branch: bool) {
        let low = self.low;
        self.position(through, before);
        if same_branch {
            self.low = self.low.min(low);
        } else {
            self.pass += 1;
        }
    }

    pub(super) fn page(&mut self, before: Option<u64>, page: &HistoryRead) {
        if page.through != self.through || before.is_none_or(|n| n > self.low) {
            self.pass += 1;
        }
        self.position(page.through, page.before);
    }
}

pub(super) enum Delivery<'a> {
    Load(&'a mut ShownTools),
    Page,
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
        let mut update = self.attach_update(id, update).await?;
        let live = matches!(delivery, Delivery::Live);
        let page = matches!(delivery, Delivery::Page);
        let (tools, projection) = match delivery {
            Delivery::Load(tools) => (tools, None),
            _ => {
                let Some(Slot::Ready(s)) = self.sessions.get_mut(id) else {
                    unreachable!()
                };
                (
                    &mut s.chain.as_mut().expect("v1 history").1,
                    live.then_some(&s.projection),
                )
            }
        };
        let key = match &update {
            _ if matches!(source, ToolSource::Other) => None,
            ToolCall(call) => Some(call.tool_call_id.clone()),
            ToolCallUpdate(call) => Some(call.tool_call_id.clone()),
            _ => None,
        };
        let mut record = None;
        if let Some(key) = key {
            let seen = tools.cards.get(&key);
            if live
                && seen.is_some()
                && matches!(source, ToolSource::Result)
                && matches!(update, ToolCall(_))
            {
                return Ok(());
            }
            let mut declaration = match source {
                ToolSource::Model(level) => level,
                _ => Declaration::Placeholder,
            };
            let mut card = Card {
                pass: tools.pass,
                page: tools.page,
                declaration,
            };
            if let Some(previous) = seen.filter(|c| c.pass == tools.pass) {
                card = *previous;
                if (page && card.page != tools.page) || matches!(update, ToolCall(_)) {
                    if declaration <= card.declaration {
                        return Ok(());
                    }
                    let mut patch = match update {
                        ToolCall(call) => acp::ToolCallUpdate::from(call),
                        ToolCallUpdate(call) => call,
                        _ => unreachable!(),
                    };
                    patch.fields.status = None;
                    patch.fields.content = None;
                    patch.fields.locations = patch.fields.locations.filter(|v| !v.is_empty());
                    update = ToolCallUpdate(patch);
                }
            } else if let ToolCallUpdate(patch) = update {
                let mut call = if let Some((call, placeholder)) =
                    projection.and_then(|p| p.tool_header(&key))
                {
                    if call.raw_input.as_ref().is_some_and(Value::is_object) {
                        declaration = Declaration::Full;
                    } else if !placeholder {
                        declaration = Declaration::Name;
                    }
                    call
                } else {
                    let id = match source {
                        ToolSource::Progress(id) => id,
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
        let params = crate::projection::notification(id, update);
        if !live {
            self.outbox.wait_for_room("session/update", &params).await?;
        }
        self.outbox.notify(&self.cx, "session/update", params)?;
        if let Some((key, card)) = record {
            tools.cards.insert(key, card);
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
