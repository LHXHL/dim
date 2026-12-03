//! Automatic input a branch capability appends to its own branch. The
//! producer guarantees the input is valid; whether it starts a turn is
//! Loop's decision at dispatch.
use dim_agent_runtime::{AgentError, Dispatcher, Result, Timeline};
use dim_agent_types::{AgentEvent, EventDraft, EventKind, InputMessageData};
use std::sync::Arc;

/// Appends `data` with `tags` to the capability's own Timeline, at load or
/// from its tasks afterwards.
pub(crate) fn append_own(
    timeline: &Timeline,
    data: InputMessageData,
    tags: Vec<String>,
) -> Result<Arc<AgentEvent>> {
    let mut draft = EventDraft::from(EventKind::InputMessage(data));
    if !tags.is_empty() {
        draft.tags = Some(tags);
    }
    timeline.append(draft)
}

/// Appends `data` after `admit` accepted it under the commit lock: a producer
/// that must refuse a write once the line ended checks it inside the commit
/// that writes the input, so nothing lands after the end that committed first.
///
/// A caller already inside that commit cannot use this: entering it again
/// waits for itself.
#[allow(
    dead_code,
    reason = "kept for the note path once it owns the end handle"
)]
pub(crate) fn append_checked(
    timeline: &Timeline,
    data: InputMessageData,
    admit: impl FnOnce() -> Result<()>,
) -> Result<Arc<AgentEvent>> {
    let draft = EventDraft::from(EventKind::InputMessage(data));
    let mut events = timeline.append_batch_registered(vec![draft], |_| admit())?;
    events
        .pop()
        .ok_or_else(|| AgentError::Closed("branch input".into()))
}

/// [`append_own`] without tags, held until the branch dispatched the input:
/// the input queue has written its `input/applied` by then, so a branch
/// opening receipt that waits for this call seals after both.
pub(crate) async fn append_own_dispatched(
    timeline: &Timeline,
    dispatcher: &Dispatcher,
    data: InputMessageData,
) -> Result<Arc<AgentEvent>> {
    let event = append_own(timeline, data, Vec::new())?;
    dispatcher
        .reached(event.sequence)
        .await
        .map_err(AgentError::from)?;
    Ok(event)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dim_agent_runtime::{
        MemoryTimelineStore, SessionConfig, Timeline, TimelineKey, TimelineStore,
    };
    use dim_agent_types::InputMode;
    use rutis::host::CtxHost;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// The admission runs inside the commit that writes the note: a note that
    /// committed first stands, and one that arrives after the end committed is
    /// refused and leaves nothing behind.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_end_that_committed_first_refuses_the_note() {
        let store: Arc<dyn TimelineStore> = Arc::new(MemoryTimelineStore::default());
        store
            .create_session("session", &SessionConfig::default())
            .await
            .unwrap();
        let timeline = Timeline::new(
            rutis::Ctx::root().unwrap(),
            TimelineKey {
                session_id: "session".into(),
                branch_id: "main".into(),
            },
            Vec::new(),
            store,
        );
        let ended = Arc::new(AtomicBool::new(false));
        let admit = {
            let ended = ended.clone();
            move || {
                if ended.load(Ordering::Acquire) {
                    Err(AgentError::BranchEnded("main".into()))
                } else {
                    Ok(())
                }
            }
        };
        append_checked(
            &timeline,
            InputMessageData::text("note before the end", Some(InputMode::Append)),
            {
                let ended = ended.clone();
                move || {
                    if ended.load(Ordering::Acquire) {
                        Err(AgentError::BranchEnded("main".into()))
                    } else {
                        Ok(())
                    }
                }
            },
        )
        .expect("a note that committed before the end stands");
        ended.store(true, Ordering::Release);
        let refused = append_checked(
            &timeline,
            InputMessageData::text("note after the end", Some(InputMode::Append)),
            admit,
        );
        assert!(
            matches!(refused, Err(AgentError::BranchEnded(_))),
            "an end that committed first refuses the note: {refused:?}"
        );
        let events = timeline
            .query(dim_agent_runtime::TimelineQuery {
                scope: dim_agent_runtime::TimelineQueryScope::Branch,
                from: None,
                through: None,
                include_publishing: true,
                query: dim_agent_runtime::QuerySpec {
                    filter: None,
                    select: dim_agent_runtime::QuerySelect::Events,
                    group_by: vec![],
                    pick: None,
                    order_by: vec![],
                },
                page: Some(dim_agent_runtime::QueryPage {
                    limit: std::num::NonZeroU64::new(16).unwrap(),
                    after: None,
                }),
            })
            .await
            .expect("the line's own facts");
        let dim_agent_runtime::QueryOutput::Events { events } = events.result else {
            unreachable!("events")
        };
        assert_eq!(
            events.len(),
            1,
            "the refused note wrote nothing: {events:?}"
        );
    }
}
