//! History resolves a checkpoint's resume point from the event id it names;
//! the timeline only returns the snapshot and its anchor.

use dim_agent_capabilities::history::HistoryRenderer;
use dim_agent_runtime::{
    BoxFuture, MemoryTimelineStore, PublishCallback, Result, SessionConfig, StoredBranch,
    StoredEvent, Timeline, TimelineKey, TimelineStore, TimelineTrace,
};
use dim_agent_types::*;
use rutis::Ctx;
use rutis::host::CtxHost;
use std::sync::{Arc, Mutex};

fn input(text: &str) -> EventDraft {
    EventKind::InputMessage(InputMessageData::text(text, None)).into()
}

fn resume_by_id(snapshot: &RecoverySnapshot, _anchor: &AgentEvent) -> Option<ProjectionCheckpoint> {
    let (event_id, sequence) = snapshot.state.split_once(':')?;
    Some(ProjectionCheckpoint {
        resume: ResumePoint {
            branch_id: "main".into(),
            sequence: sequence.parse().ok()?,
            event_id: event_id.into(),
        },
        state: ProjectionCheckpointState::default(),
    })
}

fn by_id() -> HistoryRenderer {
    HistoryRenderer {
        checkpoint_interpreter: "test/anchor",
        decode_checkpoint: resume_by_id,
        ..HistoryRenderer::default()
    }
}

/// Records the ranges each query reads, and holds the next append's
/// publication while `held` is `Some`.
#[derive(Default)]
struct Recorded {
    memory: MemoryTimelineStore,
    queries: Mutex<Vec<(String, u64, u64)>>,
    held: Mutex<Option<Option<PublishCallback>>>,
}
impl TimelineStore for Recorded {
    fn query<'a>(
        &'a self,
        scope: &'a dim_agent_runtime::TimelineReadScope,
        query: &'a dim_agent_runtime::QuerySpec,
        page: Option<&'a dim_agent_runtime::QueryPage>,
    ) -> BoxFuture<'a, Result<dim_agent_runtime::QueryResult>> {
        self.queries.lock().unwrap().extend(
            scope
                .segments
                .iter()
                .map(|segment| (segment.branch_id.clone(), segment.from, segment.through)),
        );
        self.memory.query(scope, query, page)
    }
    fn create_session<'a>(
        &'a self,
        id: &'a str,
        config: &'a SessionConfig,
    ) -> BoxFuture<'a, Result<()>> {
        self.memory.create_session(id, config)
    }
    fn rollback_session<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<()>> {
        self.memory.rollback_session(id)
    }
    fn release_session<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<()>> {
        self.memory.release_session(id)
    }
    fn session_config<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Option<SessionConfig>>> {
        self.memory.session_config(id)
    }
    fn branches<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Vec<StoredBranch>>> {
        self.memory.branches(id)
    }
    fn head<'a>(&'a self, key: &'a TimelineKey) -> BoxFuture<'a, Result<u64>> {
        self.memory.head(key)
    }
    fn batch_end<'a>(&'a self, key: &'a TimelineKey, sequence: u64) -> BoxFuture<'a, Result<()>> {
        self.memory.batch_end(key, sequence)
    }
    fn append(
        &self,
        key: TimelineKey,
        events: Vec<StoredEvent>,
        publish: PublishCallback,
    ) -> Result<()> {
        let mut held = self.held.lock().unwrap();
        if let Some(slot) = held.as_mut() {
            *slot = Some(publish);
            return Ok(());
        }
        drop(held);
        self.memory.append(key, events, publish)
    }
    fn trace<'a>(
        &'a self,
        key: &'a TimelineKey,
        sequence: u64,
    ) -> BoxFuture<'a, Result<Option<TimelineTrace>>> {
        self.memory.trace(key, sequence)
    }
    fn save_snapshot<'a>(
        &'a self,
        key: &'a TimelineKey,
        snapshot: RecoverySnapshot,
    ) -> BoxFuture<'a, Result<()>> {
        self.memory.save_snapshot(key, snapshot)
    }
    fn latest_snapshot<'a>(
        &'a self,
        key: &'a TimelineKey,
        through: u64,
        interpreter: &'a str,
    ) -> BoxFuture<'a, Result<Option<RecoverySnapshot>>> {
        self.memory.latest_snapshot(key, through, interpreter)
    }
}

#[tokio::test]
async fn a_checkpoint_resumes_at_the_event_its_id_names() {
    let store = Arc::new(Recorded::default());
    store
        .create_session("session", &SessionConfig::default())
        .await
        .unwrap();
    let key = TimelineKey {
        session_id: "session".into(),
        branch_id: "main".into(),
    };
    let writer = Timeline::new(Ctx::root().unwrap(), key.clone(), vec![], store.clone());
    let prefix = writer
        .append_batch(
            (1..=50)
                .map(|index| input(&format!("prefix {index}")))
                .collect(),
        )
        .unwrap();
    let resume = prefix[39].clone();
    let anchor = writer.append(input("anchor")).unwrap();
    writer
        .save_snapshot(RecoverySnapshot {
            sequence: anchor.sequence,
            event_id: anchor.id.clone(),
            interpreter: "test/anchor".into(),
            state: format!("{}:1", resume.id),
        })
        .await
        .unwrap();
    writer
        .append_batch(
            (1..=1000)
                .map(|index| input(&format!("tail {index}")))
                .collect(),
        )
        .unwrap();
    let reader = Timeline::restore(Ctx::root().unwrap(), key, vec![], store.clone())
        .await
        .unwrap();
    let through = reader.committed();
    let checkpoint = by_id()
        .checkpoint(&reader, through)
        .await
        .unwrap()
        .expect("the checkpoint is usable");
    assert_eq!(
        (
            checkpoint.resume.event_id.as_str(),
            checkpoint.resume.sequence
        ),
        (resume.id.as_str(), resume.sequence),
        "the resume event the id names is resolved, not the stored position"
    );
    store.queries.lock().unwrap().clear();
    let historical = by_id()
        .checkpoint(&reader, anchor.sequence)
        .await
        .unwrap()
        .expect("historical checkpoint");
    assert_eq!(historical.resume.sequence, resume.sequence);
    assert!(
        store
            .queries
            .lock()
            .unwrap()
            .iter()
            .all(|(_, _, query_through)| *query_through <= anchor.sequence),
        "historical checkpoint resume lookup must stay bounded by through"
    );
}

#[tokio::test]
async fn checkpoint_at_unpublished_through_bounds_resume_lookup_to_published_head() {
    let store = Arc::new(Recorded::default());
    store
        .create_session("checkpoint-tail", &SessionConfig::default())
        .await
        .unwrap();
    let key = TimelineKey {
        session_id: "checkpoint-tail".into(),
        branch_id: "main".into(),
    };
    let timeline = Timeline::new(Ctx::root().unwrap(), key, vec![], store.clone());
    let resume = timeline.append(input("resume")).unwrap();
    let anchor = timeline.append(input("anchor")).unwrap();
    timeline
        .save_snapshot(RecoverySnapshot {
            sequence: anchor.sequence,
            event_id: anchor.id.clone(),
            interpreter: "test/anchor".into(),
            state: format!("{}:1", resume.id),
        })
        .await
        .unwrap();
    *store.held.lock().unwrap() = Some(None);
    let pending = timeline.append(input("unpublished")).unwrap();
    assert_eq!(timeline.sequence(), anchor.sequence);
    assert_eq!(timeline.committed(), pending.sequence);

    let checkpoint = by_id()
        .checkpoint(&timeline, pending.sequence)
        .await
        .unwrap()
        .expect("checkpoint remains usable while newer events are publishing");
    assert_eq!(checkpoint.resume.event_id, resume.id);
    assert_eq!(checkpoint.resume.sequence, resume.sequence);

    let callback = store
        .held
        .lock()
        .unwrap()
        .as_mut()
        .and_then(Option::take)
        .expect("held publish callback");
    callback(Ok(()));
}

#[tokio::test]
async fn a_resume_id_the_store_does_not_hold_keeps_the_recorded_position() {
    let store = Arc::new(Recorded::default());
    store
        .create_session("session", &SessionConfig::default())
        .await
        .unwrap();
    let key = TimelineKey {
        session_id: "session".into(),
        branch_id: "main".into(),
    };
    let writer = Timeline::new(Ctx::root().unwrap(), key.clone(), vec![], store.clone());
    writer
        .append_batch(
            (1..=50)
                .map(|index| input(&format!("prefix {index}")))
                .collect(),
        )
        .unwrap();
    let anchor = writer.append(input("anchor")).unwrap();
    writer
        .save_snapshot(RecoverySnapshot {
            sequence: anchor.sequence,
            event_id: anchor.id.clone(),
            interpreter: "test/anchor".into(),
            state: "missing:40".into(),
        })
        .await
        .unwrap();
    writer
        .append_batch(
            (1..=1000)
                .map(|index| input(&format!("tail {index}")))
                .collect(),
        )
        .unwrap();
    let reader = Timeline::restore(Ctx::root().unwrap(), key, vec![], store.clone())
        .await
        .unwrap();
    let through = reader.committed();
    let checkpoint = by_id()
        .checkpoint(&reader, through)
        .await
        .unwrap()
        .expect("the checkpoint is usable");
    assert_eq!(checkpoint.resume.sequence, 40);
}
