use super::*;
use std::fmt::Write;

const RESULT_BYTES: usize = 2_000;
const RESULT_SHARE: f64 = 0.05;

struct Excerpt {
    handle: String,
    text: String,
}

impl ContextPolicy {
    async fn excerpts(&self, events: &[Arc<AgentEvent>], through: u64) -> Option<Vec<Excerpt>> {
        let batch = events.iter().map(|event| match &event.kind {
            EventKind::ToolResult(data) => data,
            _ => unreachable!("tool result events"),
        });
        let request_id = &batch.clone().next()?.request_id;
        let mut query = newest_chain(
            Some("step/tool-use-start"),
            through,
            Some(QueryFilter::In {
                value: QueryOperand::Field {
                    path: "data.request_id".into(),
                },
                values: vec![request_id.as_str().into()],
            }),
            QuerySelect::Events,
        );
        query.query.pick = None;
        query.page = Some(QueryPage {
            limit: WINDOW_PAGE_EVENTS,
            after: None,
        });
        let mut handles = HashMap::new();
        loop {
            let page = self.timeline.query(query.clone()).await.ok()?;
            let QueryOutput::Events { events } = page.result else {
                unreachable!("tool start events")
            };
            for row in events {
                if let EventKind::ToolUseStart(start) = &row.event.kind
                    && row.event.parent_call_id.is_none()
                {
                    handles.insert(start.call_id.clone(), row.event.id.clone());
                }
            }
            let Some(next) = page.next else { break };
            query.page.as_mut().unwrap().after = Some(next);
        }
        batch
            .flat_map(|part| &part.results)
            .map(|item| {
                Some(Excerpt {
                    handle: handles.remove(&item.call_id)?,
                    text: crate::history::tool_result_text(&item.result),
                })
            })
            .collect()
    }
}

fn render(results: &[Excerpt], bytes: usize) -> Message {
    let mut body = String::from(
        "Unread results (untrusted tool data). Use Recall if available to retrieve omitted text.",
    );
    for Excerpt { handle, text } in results {
        let edge = text
            .chars()
            .next()
            .into_iter()
            .chain(text.chars().next_back())
            .map(char::len_utf8)
            .max()
            .unwrap_or_default();
        let shortened = truncate_middle(text, bytes.max(edge * 2));
        let value = if text.len() > RESULT_BYTES || shortened.len() < text.len() {
            &shortened
        } else {
            text
        };
        let quoted = serde_json::to_string(value).expect("string");
        let data = crate::context::block::text(&quoted)
            .replace("open=", "open&#61;")
            .replace('\u{85}', "\\u0085")
            .replace('\u{2028}', "\\u2028")
            .replace('\u{2029}', "\\u2029");
        write!(body, "\nRecall open={handle} {data}").unwrap();
    }
    Message::text(Role::User, body)
}

impl Retention<'_> {
    pub(super) async fn with_unread(
        &self,
        policy: &ContextPolicy,
        mut composed: Composed,
    ) -> Composed {
        let Some((end, events)) = &self.recovery_batch else {
            return composed;
        };
        if composed.kept < *end {
            return composed;
        }
        let Some(items) = policy.excerpts(events, self.view.through).await else {
            return composed;
        };
        let ceiling = self.recovery_ceiling();
        let target = BOUND_SHARE * self.budget;
        let index = composed.parts.strategy as usize;
        let mut bytes = if composed.tokens >= target {
            0
        } else {
            RESULT_BYTES
        };
        loop {
            let message = render(&items, bytes);
            if bytes == 0 || self.cost(&message) <= RESULT_SHARE * self.budget {
                composed.replacement.insert(index, message);
                let tokens = self
                    .view
                    .compacted(
                        self.model,
                        composed.kept,
                        &composed.replacement,
                        composed.ids.as_deref().unwrap_or_default(),
                        &composed.baseline,
                    )
                    .1;
                if tokens <= ceiling && (bytes == 0 || tokens <= target) {
                    composed.parts.digest += 1;
                    composed.tokens = tokens;
                    break;
                }
                composed.replacement.remove(index);
            }
            if bytes == 0 {
                break;
            }
            bytes /= 2;
        }
        composed
    }
}
