use crate::{
    AgentError, BoxFuture, BranchRecord, PublishCallback, Result, SessionConfig, StoredBranch,
    StoredEvent, TimelineKey, TimelineStore, TimelineTrace,
};
use dim_agent_types::{BranchCreateAt, EventKind, ROOT_BRANCH_ID, RecoverySnapshot};
use std::{collections::BTreeMap, ops::RangeInclusive, sync::RwLock};

/// In-memory storage for standalone Agents, tests and development profiles.
#[derive(Default)]
pub struct MemoryTimelineStore(RwLock<BTreeMap<String, MemorySession>>);
struct MemorySession {
    config: SessionConfig,
    branches: BTreeMap<String, MemoryBranch>,
}
struct MemoryBranch {
    info: BranchRecord,
    /// In sequence order without gaps, so `events[n - 1]` holds sequence `n`.
    events: Vec<StoredEvent>,
    snapshots: BTreeMap<(String, u64), RecoverySnapshot>,
}
impl MemoryTimelineStore {
    pub(crate) fn remove_session(&self, id: &str) {
        self.0.write().unwrap().remove(id);
    }
}
impl TimelineStore for MemoryTimelineStore {
    fn query<'a>(
        &'a self,
        scope: &'a crate::TimelineReadScope,
        query: &'a crate::QuerySpec,
        page: Option<&'a crate::QueryPage>,
    ) -> BoxFuture<'a, Result<crate::QueryResult>> {
        Box::pin(async move {
            let sessions = self.0.read().unwrap();
            let session = sessions.get(&scope.key.session_id).ok_or_else(|| {
                AgentError::Storage(format!("unknown session {}", scope.key.session_id))
            })?;
            let mut stored = Vec::with_capacity(scope.segments.len());
            for segment in &scope.segments {
                let branch = session.branches.get(&segment.branch_id).ok_or_else(|| {
                    AgentError::Storage(format!("unknown branch {}", segment.branch_id))
                })?;
                if segment.stored_through.min(segment.through) > branch.events.len() as u64 {
                    return Err(AgentError::Storage(
                        "property read exceeds stored history".into(),
                    ));
                }
                stored.push(branch.events.as_slice());
            }
            crate::evaluate_timeline_query(&stored, scope, query, page)
        })
    }

    fn create_session<'a>(
        &'a self,
        session_id: &'a str,
        config: &'a SessionConfig,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let mut sessions = self.0.write().unwrap();
            if sessions.contains_key(session_id) {
                return Err(AgentError::Storage(format!(
                    "session {session_id} already exists"
                )));
            }
            let mut session = MemorySession {
                config: config.clone(),
                branches: BTreeMap::new(),
            };
            session.branches.insert(
                ROOT_BRANCH_ID.into(),
                MemoryBranch {
                    info: BranchRecord {
                        id: ROOT_BRANCH_ID.into(),
                        parent: None,
                        branch_point: None,
                        create_anchor: None,
                        title: None,
                    },
                    events: vec![],
                    snapshots: BTreeMap::new(),
                },
            );
            sessions.insert(session_id.into(), session);
            Ok(())
        })
    }
    fn rollback_session<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.remove_session(session_id);
            Ok(())
        })
    }
    fn release_session<'a>(&'a self, _session_id: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Ok(()) })
    }
    fn session_config<'a>(
        &'a self,
        session_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<SessionConfig>>> {
        Box::pin(async move {
            Ok(self
                .0
                .read()
                .unwrap()
                .get(session_id)
                .map(|s| s.config.clone()))
        })
    }
    fn branches<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, Result<Vec<StoredBranch>>> {
        Box::pin(async move {
            let sessions = self.0.read().unwrap();
            let session = sessions
                .get(session_id)
                .ok_or_else(|| AgentError::Storage(format!("unknown session {session_id}")))?;
            Ok(session
                .branches
                .values()
                .map(|branch| StoredBranch {
                    info: branch.info.clone(),
                    sequence: branch.events.len() as u64,
                })
                .collect())
        })
    }
    fn head<'a>(&'a self, key: &'a TimelineKey) -> BoxFuture<'a, Result<u64>> {
        Box::pin(async move {
            let sessions = self.0.read().unwrap();
            let session = sessions.get(&key.session_id).ok_or_else(|| {
                AgentError::Storage(format!("unknown session {}", key.session_id))
            })?;
            let branch = session
                .branches
                .get(&key.branch_id)
                .ok_or_else(|| AgentError::Storage(format!("unknown branch {}", key.branch_id)))?;
            Ok(branch.events.len() as u64)
        })
    }
    fn batch_end<'a>(&'a self, key: &'a TimelineKey, sequence: u64) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            if self.batch_end_at(key, sequence).await? > sequence {
                return Err(AgentError::InvalidInput(format!(
                    "sequence {sequence} is inside an atomic batch"
                )));
            }
            Ok(())
        })
    }
    fn batch_end_at<'a>(
        &'a self,
        key: &'a TimelineKey,
        sequence: u64,
    ) -> BoxFuture<'a, Result<u64>> {
        Box::pin(async move {
            if sequence == 0 {
                return Ok(0);
            }
            let sessions = self.0.read().unwrap();
            let session = sessions.get(&key.session_id).ok_or_else(|| {
                AgentError::Storage(format!("unknown session {}", key.session_id))
            })?;
            let branch = session
                .branches
                .get(&key.branch_id)
                .ok_or_else(|| AgentError::Storage(format!("unknown branch {}", key.branch_id)))?;
            let record = branch.events.get((sequence - 1) as usize).ok_or_else(|| {
                AgentError::Storage(format!("Timeline has no sequence {sequence}"))
            })?;
            Ok(record.batch_end)
        })
    }
    fn append(
        &self,
        key: TimelineKey,
        events: Vec<StoredEvent>,
        publish: PublishCallback,
    ) -> Result<()> {
        let mut sessions = self.0.write().unwrap();
        let session = sessions
            .get_mut(&key.session_id)
            .ok_or_else(|| AgentError::Storage(format!("unknown session {}", key.session_id)))?;
        let branch = session
            .branches
            .get(&key.branch_id)
            .ok_or_else(|| AgentError::Storage(format!("unknown branch {}", key.branch_id)))?;
        let first = branch
            .events
            .last()
            .map_or(1, |record| record.event.sequence + 1);
        for (expected, record) in (first..).zip(&events) {
            if record.event.sequence != expected {
                return Err(AgentError::Storage(
                    "Timeline sequence is not contiguous".into(),
                ));
            }
        }
        for record in &events {
            if let EventKind::BranchCreate(data) = &record.event.kind {
                session.branches.insert(
                    data.branch.clone(),
                    MemoryBranch {
                        info: BranchRecord {
                            id: data.branch.clone(),
                            parent: Some(key.branch_id.clone()),
                            branch_point: Some(match data.at {
                                BranchCreateAt::Create {} => record.event.sequence,
                                BranchCreateAt::Sequence { sequence } => sequence,
                            }),
                            create_anchor: Some(record.event.sequence),
                            title: Some(dim_agent_types::branch_title(
                                data.title.as_deref(),
                                &data.prompt,
                            )),
                        },
                        events: vec![],
                        snapshots: BTreeMap::new(),
                    },
                );
            }
        }
        session
            .branches
            .get_mut(&key.branch_id)
            .expect("the branch was checked before the batch was accepted")
            .events
            .extend(events);
        drop(sessions);
        publish(Ok(()));
        Ok(())
    }
    fn read_segments<'a>(
        &'a self,
        session_id: &'a str,
        segments: Vec<(String, RangeInclusive<u64>)>,
    ) -> BoxFuture<'a, Result<Vec<Vec<StoredEvent>>>> {
        Box::pin(async move {
            let sessions = self.0.read().unwrap();
            segments
                .into_iter()
                .map(|(branch, range)| {
                    let session = sessions.get(session_id).ok_or_else(|| {
                        AgentError::Storage(format!("unknown session {session_id}"))
                    })?;
                    let events = &session
                        .branches
                        .get(&branch)
                        .ok_or_else(|| AgentError::Storage(format!("unknown branch {branch}")))?
                        .events;
                    let end = *range.end();
                    if end == 0 {
                        return Ok(vec![]);
                    }
                    if events
                        .get((end - 1) as usize)
                        .is_some_and(|r| r.batch_end > end)
                    {
                        return Err(AgentError::InvalidInput(format!(
                            "sequence {end} is inside an atomic batch"
                        )));
                    }
                    Ok(events
                        .iter()
                        .filter(|r| range.contains(&r.event.sequence))
                        .cloned()
                        .collect())
                })
                .collect()
        })
    }

    fn trace<'a>(
        &'a self,
        key: &'a TimelineKey,
        sequence: u64,
    ) -> BoxFuture<'a, Result<Option<TimelineTrace>>> {
        Box::pin(async move {
            if sequence == 0 {
                return Ok(None);
            }
            Ok(self
                .0
                .read()
                .unwrap()
                .get(&key.session_id)
                .and_then(|s| s.branches.get(&key.branch_id))
                .and_then(|b| b.events.get((sequence - 1) as usize))
                .and_then(|e| e.trace.clone()))
        })
    }
    fn save_snapshot<'a>(
        &'a self,
        key: &'a TimelineKey,
        snapshot: RecoverySnapshot,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let mut sessions = self.0.write().unwrap();
            let branch = sessions
                .get_mut(&key.session_id)
                .and_then(|session| session.branches.get_mut(&key.branch_id))
                .ok_or_else(|| AgentError::Storage("snapshot branch is missing".into()))?;
            let valid = snapshot
                .sequence
                .checked_sub(1)
                .and_then(|index| branch.events.get(index as usize))
                .is_some_and(|record| record.event.id == snapshot.event_id);
            if !valid {
                return Err(AgentError::InvalidInput(
                    "snapshot anchor is not the identified event".into(),
                ));
            }
            branch
                .snapshots
                .insert((snapshot.interpreter.clone(), snapshot.sequence), snapshot);
            Ok(())
        })
    }
    fn latest_snapshot<'a>(
        &'a self,
        key: &'a TimelineKey,
        through: u64,
        interpreter: &'a str,
    ) -> BoxFuture<'a, Result<Option<RecoverySnapshot>>> {
        Box::pin(async move {
            Ok(self
                .0
                .read()
                .unwrap()
                .get(&key.session_id)
                .and_then(|s| s.branches.get(&key.branch_id))
                .and_then(|b| {
                    b.snapshots
                        .range((interpreter.to_owned(), 0)..=(interpreter.to_owned(), through))
                        .next_back()
                        .map(|(_, snapshot)| snapshot.clone())
                }))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dim_agent_types::{AgentEvent, InputMessageData};
    use std::sync::Arc;

    fn key() -> TimelineKey {
        TimelineKey {
            session_id: "session".into(),
            branch_id: "main".into(),
        }
    }

    fn stored(sequence: u64, batch_end: u64) -> StoredEvent {
        StoredEvent {
            event: Arc::new(AgentEvent {
                id: format!("event-{sequence}"),
                sequence,
                create_at: 0,
                tags: None,
                parent_call_id: None,
                kind: EventKind::InputMessage(InputMessageData::text(
                    format!("event {sequence}"),
                    None,
                )),
            }),
            trace: None,
            batch_end,
        }
    }

    fn callback() -> (tokio::sync::oneshot::Receiver<Result<()>>, PublishCallback) {
        let (sent, received) = tokio::sync::oneshot::channel();
        (
            received,
            Box::new(move |result| {
                let _ = sent.send(result);
            }),
        )
    }

    async fn session(store: &MemoryTimelineStore) {
        store
            .create_session("session", &SessionConfig::default())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn contiguous_appends_store_events_in_sequence_order() {
        let store = MemoryTimelineStore::default();
        session(&store).await;
        let (mut published, publish) = callback();
        store
            .append(key(), vec![stored(1, 2), stored(2, 2)], publish)
            .unwrap();
        assert!(published.try_recv().expect("the append publishes").is_ok());
        assert_eq!(store.head(&key()).await.unwrap(), 2);
        let events = store.read(&key(), 1..=2).await.unwrap();
        assert_eq!(
            events
                .iter()
                .map(|record| record.event.sequence)
                .collect::<Vec<_>>(),
            [1, 2]
        );
    }

    #[tokio::test]
    async fn an_append_after_a_gap_is_rejected_without_writing() {
        let store = MemoryTimelineStore::default();
        session(&store).await;
        store
            .append(
                key(),
                vec![stored(1, 1)],
                Box::new(|result| result.unwrap()),
            )
            .unwrap();
        let (mut published, publish) = callback();
        let error = store
            .append(key(), vec![stored(3, 3)], publish)
            .unwrap_err();
        assert!(
            matches!(&error, AgentError::Storage(message) if message == "Timeline sequence is not contiguous"),
            "{error}"
        );
        assert!(
            published.try_recv().is_err(),
            "a rejected batch publishes no completion"
        );
        assert_eq!(store.head(&key()).await.unwrap(), 1);
        let events = store.read(&key(), 1..=1).await.unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event.sequence, 1);
    }

    #[tokio::test]
    async fn an_append_with_a_gap_inside_its_batch_is_rejected_without_writing() {
        let store = MemoryTimelineStore::default();
        session(&store).await;
        store
            .append(
                key(),
                vec![stored(1, 1)],
                Box::new(|result| result.unwrap()),
            )
            .unwrap();
        let (mut published, publish) = callback();
        let error = store
            .append(key(), vec![stored(2, 2), stored(4, 4)], publish)
            .unwrap_err();
        assert!(
            matches!(&error, AgentError::Storage(message) if message == "Timeline sequence is not contiguous"),
            "{error}"
        );
        assert!(
            published.try_recv().is_err(),
            "a rejected batch publishes no completion"
        );
        assert_eq!(store.head(&key()).await.unwrap(), 1);
        assert_eq!(store.read(&key(), 1..=1).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_first_append_must_start_at_sequence_one() {
        let store = MemoryTimelineStore::default();
        session(&store).await;
        let (mut published, publish) = callback();
        let error = store
            .append(key(), vec![stored(2, 2)], publish)
            .unwrap_err();
        assert!(
            matches!(&error, AgentError::Storage(message) if message == "Timeline sequence is not contiguous"),
            "{error}"
        );
        assert!(published.try_recv().is_err());
        assert_eq!(store.head(&key()).await.unwrap(), 0);
    }
}
