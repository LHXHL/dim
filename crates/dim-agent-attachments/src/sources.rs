use dim_agent_capabilities::{
    host::{SessionFileErrorCode, SessionFiles},
    methods::{self, RpcError},
    timeline_tree::TimelineTree,
};
use dim_agent_runtime::{
    QueryFilter, QueryOperand, QueryOrder, QueryOrderKey, QueryOutput, QueryPage, QuerySelect,
    QuerySpec, QueryValue, TimelineQuery, TimelineQueryDirection, TimelineQueryScope,
};
use dim_agent_types::{AgentEvent, ContentBlock, EventKind, ImageSourceType, ToolContent};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::HashMap, num::NonZeroU64};
use tokio_util::sync::CancellationToken;

const EVENT_LIMIT: u64 = 16;
const ITEM_LIMIT: usize = 50;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Params {
    session_id: String,
    branch_id: String,
    through: Option<u64>,
    after: Option<Cursor>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Cursor {
    session_id: String,
    branch_id: String,
    through: u64,
    source_sequence: u64,
    group: usize,
    item: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Page<'a> {
    session_id: &'a str,
    branch_id: &'a str,
    through: u64,
    sources: Vec<Source<'a>>,
    next: Option<Cursor>,
}

#[derive(Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum Origin<'a> {
    UserAttachment,
    GeneratedMedia {
        turn_id: &'a str,
        request_id: &'a str,
        call_id: &'a str,
        result_index: usize,
    },
}

#[derive(Serialize)]
struct Source<'a> {
    #[serde(flatten)]
    occurrence: Occurrence<'a>,
    bytes: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Occurrence<'a> {
    event_id: &'a str,
    sequence: u64,
    created_at: u64,
    item_index: usize,
    #[serde(flatten)]
    origin: Origin<'a>,
    file_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    media_type: Option<&'a str>,
}

fn image(block: Option<&ContentBlock>) -> Option<(&str, &str)> {
    let ContentBlock::Image { source } = block? else {
        return None;
    };
    if source.source_type == ImageSourceType::File {
        Some((source.file_id.as_deref()?, &source.media_type))
    } else {
        None
    }
}

pub(super) async fn read(
    tree: &TimelineTree,
    files: &SessionFiles,
    session: &str,
    p: Params,
    cancel: &CancellationToken,
) -> Result<Value, RpcError> {
    if p.session_id != session {
        return Err(RpcError::invalid("Session identity mismatch"));
    }
    let head = tree.line(p.branch_id.clone())?.head;
    let through = p.through.unwrap_or(head);
    if through > head {
        return Err(RpcError::invalid(
            "Cutoff exceeds the published branch head",
        ));
    }
    let mut ceiling = through;
    let (mut group, mut item) = (0, 0);
    if let Some(after) = p.after {
        if after.session_id != session
            || after.branch_id != p.branch_id
            || p.through != Some(after.through)
            || after.source_sequence == 0
            || after.source_sequence > through
        {
            return Err(RpcError::invalid(
                "Source cursor does not match the requested window",
            ));
        }
        ceiling = after.source_sequence;
        (group, item) = (after.group, after.item);
    }
    let cursor = |source_sequence, group, item| Cursor {
        session_id: session.into(),
        branch_id: p.branch_id.clone(),
        through,
        source_sequence,
        group,
        item,
    };
    let field_in = |path: &str, values| QueryFilter::In {
        value: QueryOperand::Field { path: path.into() },
        values,
    };
    let mut query = TimelineQuery {
        scope: TimelineQueryScope::Branch,
        through: Some(ceiling),
        from: None,
        include_publishing: false,
        query: QuerySpec {
            filter: Some(field_in(
                "kind",
                vec!["input/message".into(), "step/tool-result".into()],
            )),
            select: QuerySelect::Fields {
                fields: vec!["position.sequence".into()],
            },
            group_by: vec![],
            pick: None,
            order_by: vec![QueryOrder {
                key: QueryOrderKey::Position,
                direction: TimelineQueryDirection::Descending,
            }],
        },
        page: Some(QueryPage {
            limit: NonZeroU64::new(EVENT_LIMIT).unwrap(),
            after: None,
        }),
    };
    let positions = tree.read(p.branch_id.clone(), query.clone()).await?;
    let QueryOutput::Rows { rows } = positions.result else {
        unreachable!("selected positions")
    };
    let mut page = Page {
        session_id: session,
        branch_id: &p.branch_id,
        through,
        sources: Vec::new(),
        next: None,
    };
    if rows.is_empty() {
        return methods::reply(page);
    }
    let values = rows
        .into_iter()
        .map(|row| {
            let Some(QueryValue::Value { value }) = row.values.into_iter().next() else {
                unreachable!("sequence")
            };
            value
        })
        .collect();
    query.query.filter = Some(field_in("position.sequence", values));
    query.query.select = QuerySelect::Events;
    query.query.order_by.clear();
    let events = tree.read(p.branch_id.clone(), query).await?;
    let QueryOutput::Events { events } = events.result else {
        unreachable!("selected events")
    };
    let mut sizes = HashMap::new();
    let mut remaining = ITEM_LIMIT;
    for entry in events.iter().rev() {
        let event = &entry.event;
        if (group != 0 || item != 0) && event.sequence != ceiling {
            return Err(RpcError::invalid(
                "Source cursor does not identify an event",
            ));
        }
        loop {
            if remaining == 0 {
                page.next = Some(cursor(event.sequence, group, item));
                return methods::reply(page);
            }
            remaining -= 1;
            let (row, next) = occurrence(event, group, item)?;
            if let Some(row) = row {
                let size = match sizes.entry(row.file_id) {
                    std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        let size = match files
                            .0
                            .size(session.into(), row.file_id.into(), cancel.clone())
                            .await
                        {
                            Ok(bytes) => Some(bytes),
                            Err(error)
                                if matches!(
                                    error.code,
                                    SessionFileErrorCode::Invalid | SessionFileErrorCode::NotFound
                                ) =>
                            {
                                None
                            }
                            Err(error) => return Err(super::put_error(error)),
                        };
                        *entry.insert(size)
                    }
                };
                if let Some(bytes) = size {
                    page.sources.push(Source {
                        occurrence: row,
                        bytes,
                    });
                }
            }
            let Some(position) = next else { break };
            (group, item) = position;
        }
        (group, item) = (0, 0);
    }
    if positions.next.is_some() {
        page.next = Some(cursor(events[0].event.sequence - 1, 0, 0));
    }
    methods::reply(page)
}

type Location = (usize, usize);

fn occurrence(
    event: &AgentEvent,
    group: usize,
    item: usize,
) -> Result<(Option<Occurrence<'_>>, Option<Location>), RpcError> {
    let mut name = None;
    let mut media_type = None;
    let (origin, file_id, groups, count) = match &event.kind {
        EventKind::InputMessage(input) => {
            let blocks = input
                .user
                .as_ref()
                .map_or(&[][..], |user| user.content.as_slice());
            let id = if let Some((id, mime)) = image(blocks.get(item)) {
                media_type = Some(mime);
                Some(id)
            } else if let Some(file) = item
                .checked_sub(blocks.len())
                .and_then(|i| input.files.get(i))
            {
                name = Some(file.name.as_str());
                Some(file.file_id.as_str())
            } else {
                None
            };
            (
                Origin::UserAttachment,
                id,
                1,
                blocks.len() + input.files.len(),
            )
        }
        EventKind::ToolResult(data) => {
            if data.results.is_empty() && (group, item) == (0, 0) {
                return Ok((None, None));
            }
            let result = data
                .results
                .get(group)
                .ok_or_else(|| RpcError::invalid("Source cursor result is out of range"))?;
            let blocks = match &result.result.content {
                ToolContent::Blocks(blocks) => blocks.as_slice(),
                _ => &[],
            };
            let found = image(blocks.get(item));
            media_type = found.map(|(_, mime)| mime);
            let origin = Origin::GeneratedMedia {
                turn_id: &data.turn_id,
                request_id: &data.request_id,
                call_id: &result.call_id,
                result_index: group,
            };
            (
                origin,
                found.map(|(id, _)| id),
                data.results.len(),
                blocks.len(),
            )
        }
        _ => unreachable!("source event kind"),
    };
    if group >= groups.max(1) || item >= count.max(1) {
        return Err(RpcError::invalid("Source cursor item is out of range"));
    }
    let row = file_id.map(|file_id| Occurrence {
        event_id: &event.id,
        sequence: event.sequence,
        created_at: event.create_at,
        item_index: item,
        origin,
        file_id,
        name,
        media_type,
    });
    let next = if item + 1 < count {
        Some((group, item + 1))
    } else if group + 1 < groups {
        Some((group + 1, 0))
    } else {
        None
    };
    Ok((row, next))
}
