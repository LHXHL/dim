use super::{
    SqliteStorage, WorktreeDirectory,
    codec::{
        self, CONTENT_BUDGET, ContentRow, ListReferences, Previous, Reader, RequestBodies, Values,
        WireEvent,
    },
    files,
    metadata::Titles,
    postgres::{PostgresStorage, PostgresTimelineStore},
    sqlite::{LaunchKeyInput, error, record_launch_key},
};
use crate::protocol::SessionOrigin;
use dim_agent_capabilities::{
    file_access::{WorktreeAssociation, WorktreeAssociationError, WorktreeAssociations},
    host::SessionFiles,
};
use dim_agent_runtime::Names;
use dim_agent_runtime::{
    AgentError, BoxFuture, BranchRecord, PublishCallback, ReplyLanguage, Result, SessionConfig,
    StoredBranch, StoredEvent, TimelineKey, TimelineStore, TimelineStoreBinding, TimelineTrace,
    panic_message,
};
use dim_agent_types::{
    AgentEvent, BranchCreateAt, EventKind, ModelRequest, ROOT_BRANCH_ID, RecoverySnapshot,
    SessionForkedData,
    grant::{GrantKind, GrantMode, SessionGrant},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use rutis::Ctx;
use rutis::host::{CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    ops::RangeInclusive,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex, Weak, mpsc},
    thread,
    time::{Duration, Instant},
};

/// Rounds of output deltas alone wait until this long after the previous
/// round started (timeline storage §3).
const ROUND_WINDOW: Duration = Duration::from_millis(20);

struct Pending {
    batch: TimelineBatch,
    publish: Option<PublishCallback>,
}
pub(super) struct TimelineBatch {
    key: TimelineKey,
    events: Vec<StoredEvent>,
    #[cfg(test)]
    fault: Option<fn(&str)>,
}
impl Pending {
    fn publish(&mut self, result: Result<()>) {
        if let Some(publish) = self.publish.take()
            && let Err(panic) = catch_unwind(AssertUnwindSafe(|| publish(result)))
        {
            tracing::error!(session_id = %self.batch.key.session_id, branch_id = %self.batch.key.branch_id, panic = %panic_message(panic), "Timeline publication callback panicked");
        }
    }
}
impl Drop for Pending {
    fn drop(&mut self) {
        if self.publish.is_some() {
            self.publish(Err(error(
                "Timeline writer stopped before publishing the batch",
            )));
        }
    }
}
enum Command {
    Append(Pending),
    #[cfg(test)]
    Rollback {
        session_id: String,
        done: tokio::sync::oneshot::Sender<Result<()>>,
        #[cfg(test)]
        fault: Option<fn()>,
    },
    Release {
        session_id: String,
        done: tokio::sync::oneshot::Sender<Result<()>>,
    },
    Close,
    #[cfg(test)]
    Panic,
}

/// Holds one Timeline publication for race flow tests. Feature `testing` only;
/// production builds have no hook.
#[cfg(feature = "testing")]
pub mod testing {
    use super::{StoredEvent, TimelineKey};
    use std::path::PathBuf;
    use std::sync::{Arc, Condvar, Mutex};
    use tokio::sync::mpsc;

    type Hold = (
        String,
        String,
        String,
        mpsc::UnboundedSender<()>,
        Arc<(Mutex<bool>, Condvar)>,
    );
    static HOLDS: Mutex<Vec<Hold>> = Mutex::new(Vec::new());

    /// One line's publication of `kind`, stopped after its rows commit and
    /// before the writer reports it.
    pub struct HeldPublication {
        session: String,
        branch: String,
        kind: String,
        arrived: mpsc::UnboundedReceiver<()>,
        release: Arc<(Mutex<bool>, Condvar)>,
    }
    impl HeldPublication {
        /// Resolves once the batch is committed and held before publication.
        pub async fn arrived(&mut self) {
            let _ = self.arrived.recv().await;
        }
        /// Lets the held publication continue.
        pub fn release(&self) {
            let (released, wake) = &*self.release;
            *released.lock().unwrap() = true;
            wake.notify_all();
        }
    }
    impl Drop for HeldPublication {
        fn drop(&mut self) {
            self.release();
            let (session, branch, kind) = (
                std::mem::take(&mut self.session),
                std::mem::take(&mut self.branch),
                std::mem::take(&mut self.kind),
            );
            HOLDS
                .lock()
                .unwrap()
                .retain(|(held_session, held_branch, held_kind, ..)| {
                    *held_session != session || *held_branch != branch || *held_kind != kind
                });
        }
    }

    /// Holds the next batch of `kind` on `branch_id` in `session_id` after its
    /// rows commit and before it is published. The tests of one process run in
    /// parallel, so the key is the Session, the line and the kind.
    pub fn hold_publication(session_id: &str, branch_id: &str, kind: &str) -> HeldPublication {
        let (arrived, arrivals) = mpsc::unbounded_channel();
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        HOLDS.lock().unwrap().push((
            session_id.to_owned(),
            branch_id.to_owned(),
            kind.to_owned(),
            arrived,
            release.clone(),
        ));
        HeldPublication {
            session: session_id.to_owned(),
            branch: branch_id.to_owned(),
            kind: kind.to_owned(),
            arrived: arrivals,
            release,
        }
    }

    /// Stops the writer when this batch carries the armed kind. It runs on the
    /// writer thread, so the hold takes no async lock and holds none while it
    /// waits.
    pub(super) fn publication(key: &TimelineKey, events: &[StoredEvent]) {
        let found = {
            let mut holds = HOLDS.lock().unwrap();
            let Some(index) = holds.iter().position(|(session, branch, kind, ..)| {
                session == &key.session_id
                    && branch == &key.branch_id
                    && events.iter().any(|record| record.event.kind.key() == kind)
            }) else {
                return;
            };
            let hold = holds.remove(index);
            (hold.3, hold.4)
        };
        let _ = found.0.send(());
        let (released, wake) = &*found.1;
        let mut released = released.lock().unwrap();
        while !*released {
            released = wake.wait(released).unwrap();
        }
    }

    type ResolutionWatch = (
        PathBuf,
        mpsc::UnboundedSender<()>,
        Arc<(Mutex<bool>, Condvar)>,
    );
    static RESOLUTION_WATCHES: Mutex<Vec<ResolutionWatch>> = Mutex::new(Vec::new());

    /// One registered watch of the output-root resolution the admission
    /// comparison runs (#2204). Feature `testing` only; production builds
    /// have no hook. The tests of one process run in parallel, so the watch
    /// matches the exact output-root path the store resolves and never
    /// observes another test's root.
    pub struct RootResolutionWatch {
        output_root: PathBuf,
        arrivals: mpsc::UnboundedReceiver<()>,
        release: Arc<(Mutex<bool>, Condvar)>,
    }
    impl RootResolutionWatch {
        /// Resolves once the resolution is entered. For a hold, the
        /// resolution thread is parked at that point.
        pub async fn arrived(&mut self) {
            let _ = self.arrivals.recv().await;
        }
        /// The arrivals drained so far: how often the watched root resolved.
        pub fn count(&mut self) -> usize {
            let mut count = 0;
            while self.arrivals.try_recv().is_ok() {
                count += 1;
            }
            count
        }
        /// Lets a held resolution continue; a no-op for a pure observer.
        pub fn release(&self) {
            let (released, wake) = &*self.release;
            *released.lock().unwrap() = true;
            wake.notify_all();
        }
    }
    impl Drop for RootResolutionWatch {
        fn drop(&mut self) {
            self.release();
            let output_root = std::mem::take(&mut self.output_root);
            RESOLUTION_WATCHES
                .lock()
                .unwrap()
                .retain(|(root, ..)| *root != output_root);
        }
    }

    fn watch(output_root: PathBuf, released: bool) -> RootResolutionWatch {
        let (arrived, arrivals) = mpsc::unbounded_channel();
        let release = Arc::new((Mutex::new(released), Condvar::new()));
        RESOLUTION_WATCHES
            .lock()
            .unwrap()
            .push((output_root.clone(), arrived, release.clone()));
        RootResolutionWatch {
            output_root,
            arrivals,
            release,
        }
    }

    /// Reports every output-root resolution of `output_root` without
    /// disturbing it: the watch counts how often the admission comparison
    /// resolves the root at all.
    pub fn observe_root_resolutions(output_root: PathBuf) -> RootResolutionWatch {
        watch(output_root, true)
    }

    /// Parks the next output-root resolution of `output_root` at its entry
    /// until [`RootResolutionWatch::release`]. It runs on the resolving
    /// thread, so the hold takes no async lock and holds none while it waits.
    pub fn hold_root_resolutions(output_root: PathBuf) -> RootResolutionWatch {
        watch(output_root, false)
    }

    /// Runs at the entry of every output-root resolution; production builds
    /// carry no hook.
    pub(super) fn resolution(output_root: &std::path::Path) {
        let found = {
            let watches = RESOLUTION_WATCHES.lock().unwrap();
            watches
                .iter()
                .filter(|(root, ..)| root == output_root)
                .map(|(_, arrived, release)| (arrived.clone(), release.clone()))
                .collect::<Vec<_>>()
        };
        for (arrived, release) in found {
            let _ = arrived.send(());
            let (released, wake) = &*release;
            let mut released = released.lock().unwrap();
            while !*released {
                released = wake.wait(released).unwrap();
            }
        }
    }
}

/// One process writer batches every Session; only pending events reside here.
pub struct SqliteTimelineStore {
    pub(super) db: Arc<SqliteStorage>,
    /// Bytes of decoded request content each read keeps.
    content_budget: usize,
    /// Schedules a Session-file sweep after a commit released owner rows.
    sweep_files: Arc<tokio::sync::Notify>,
    admission: Mutex<Admission>,
    worker: Mutex<Option<thread::JoinHandle<()>>>,
    closing: Mutex<Option<tokio::sync::watch::Receiver<Option<Result<()>>>>>,
    memo_enabled: bool,
    #[cfg(feature = "testing")]
    node_loads: Mutex<codec::NodeLoads>,
    #[cfg(feature = "testing")]
    query_statistics: Arc<Mutex<Option<Vec<super::query::QueryStatementStats>>>>,
    #[cfg(feature = "testing")]
    query_failure: Mutex<Option<(u64, rusqlite::Error)>>,
    #[cfg(feature = "testing")]
    round_deadlines: Mutex<Vec<Option<Instant>>>,
}
struct Admission {
    sender: mpsc::Sender<Command>,
    failures: BTreeMap<String, AgentError>,
    closed: bool,
}
/// Per Session and branch, the last request row the writer committed: its
/// sequence, its request while the runtime still holds it, and its list.
pub(super) type Memo = BTreeMap<String, BTreeMap<String, MemoEntry>>;
pub(super) struct MemoEntry {
    sequence: u64,
    request: Weak<ModelRequest>,
    refs: ListReferences,
}
/// What the writer prepared for one Session's batches of a round before
/// its write transaction (§6.1 of the request storage design).
struct Prepared {
    /// Per batch and record, the lists of its event request and request
    /// drafts, in `codec::drafts` order; empty for other records.
    lists: Vec<Vec<Vec<Option<ListReferences>>>>,
    /// The nodes and changed `tools` and `system` the lists add.
    content: Vec<ContentRow>,
    /// Per branch, the last request of the round, for the memo.
    last: BTreeMap<String, (u64, Arc<ModelRequest>, ListReferences)>,
}
/// The requests a Session's preparation has encoded so far in a round.
#[derive(Default)]
struct Round {
    /// Per branch, its request records, in order.
    requests: BTreeMap<String, Vec<Previous>>,
    /// Branches created in the round: parent and cut.
    created: BTreeMap<String, (String, u64)>,
    /// The parent of each node the round adds, which no later record of the
    /// round can load from the store.
    fresh: HashMap<String, Option<String>>,
}
impl SqliteTimelineStore {
    pub fn new(db: Arc<SqliteStorage>) -> Arc<Self> {
        Self::start(db, CONTENT_BUDGET, true, ROUND_WINDOW)
    }
    /// A store whose reads keep at most `bytes` of decoded request content;
    /// flow tests make it small to force evictions. Feature `testing` only.
    #[cfg(feature = "testing")]
    pub fn with_content_budget(db: Arc<SqliteStorage>, bytes: usize) -> Arc<Self> {
        Self::start(db, bytes, true, ROUND_WINDOW)
    }
    /// A store whose writer has no memo, so that every request write reads
    /// its previous request from the store. Feature `testing` only.
    #[cfg(feature = "testing")]
    pub fn without_writer_memo(db: Arc<SqliteStorage>) -> Arc<Self> {
        Self::start(db, CONTENT_BUDGET, false, ROUND_WINDOW)
    }
    /// A store whose rounds of output deltas wait until `window` after the
    /// previous round started; a flow test makes it longer than its publish
    /// timeout, so that a wait the writer should end or not begin fails the
    /// test. Feature `testing` only.
    #[cfg(feature = "testing")]
    pub fn with_round_window(db: Arc<SqliteStorage>, window: Duration) -> Arc<Self> {
        Self::start(db, CONTENT_BUDGET, true, window)
    }
    /// For each write round since the last call, the instant until which it
    /// was to wait for more batches: the window after the previous round
    /// started when it began with output deltas, `None` when it started at
    /// once. Feature `testing` only.
    #[cfg(feature = "testing")]
    pub fn take_round_deadlines(&self) -> Vec<Option<Instant>> {
        std::mem::take(&mut *self.round_deadlines.lock().unwrap())
    }
    /// The node rows reads and the writer loaded since the last call, how
    /// they were spread over connection holds, and the nodes the writer
    /// encoded. Feature `testing` only.
    #[cfg(feature = "testing")]
    pub fn take_node_loads(&self) -> codec::NodeLoads {
        std::mem::take(&mut *self.node_loads.lock().unwrap())
    }
    /// Makes the next query pinned at `through` encounter this driver error.
    #[cfg(feature = "testing")]
    pub fn fail_query_at(&self, through: u64, failure: rusqlite::Error) {
        *self.query_failure.lock().unwrap() = Some((through, failure));
    }
    /// Starts SQL selection diagnostics on this store; feature `testing` only.
    /// Records actual statement counters and plans, without bound parameter values.
    #[cfg(feature = "testing")]
    pub fn record_query_statistics(&self) {
        *self.query_statistics.lock().unwrap() = Some(Vec::new());
    }
    /// Ends diagnostics and returns the statements recorded since enabling them.
    #[cfg(feature = "testing")]
    pub fn take_query_statistics(&self) -> Vec<super::query::QueryStatementStats> {
        self.query_statistics
            .lock()
            .unwrap()
            .take()
            .unwrap_or_default()
    }
    /// The requests of Session `session` the writer memo can still reach.
    /// Feature `testing` only.
    #[cfg(feature = "testing")]
    pub fn writer_memo_requests(&self, session: &str) -> usize {
        if self.memo_enabled {
            self.db
                .timeline_memo
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(session)
                .map_or(0, |branches| {
                    branches
                        .values()
                        .filter(|entry| entry.request.strong_count() > 0)
                        .count()
                })
        } else {
            0
        }
    }
    fn start(
        db: Arc<SqliteStorage>,
        content_budget: usize,
        memo: bool,
        window: Duration,
    ) -> Arc<Self> {
        let (sender, receiver) = mpsc::channel();
        let store = Arc::new(Self {
            db,
            content_budget,
            sweep_files: Arc::new(tokio::sync::Notify::new()),
            admission: Mutex::new(Admission {
                sender,
                failures: BTreeMap::new(),
                closed: false,
            }),
            worker: Mutex::new(None),
            closing: Mutex::new(None),
            memo_enabled: memo,
            #[cfg(feature = "testing")]
            node_loads: Mutex::default(),
            #[cfg(feature = "testing")]
            query_statistics: Arc::default(),
            #[cfg(feature = "testing")]
            query_failure: Mutex::default(),
            #[cfg(feature = "testing")]
            round_deadlines: Mutex::default(),
        });
        let weak = Arc::downgrade(&store);
        let writer = thread::spawn(move || {
            let mut last_round: Option<Instant> = None;
            let mut control = None;
            loop {
                let command = match control.take().or_else(|| receiver.recv().ok()) {
                    Some(command) => command,
                    None => break,
                };
                let first = match command {
                    Command::Append(first) => first,
                    #[cfg(test)]
                    Command::Rollback {
                        session_id,
                        done,
                        #[cfg(test)]
                        fault,
                    } => {
                        let Some(store) = weak.upgrade() else { break };
                        let result = writer_operation(|| {
                            store.rollback_creation(
                                &session_id,
                                #[cfg(test)]
                                fault,
                            )
                        });
                        let _ = done.send(result);
                        continue;
                    }
                    Command::Release { session_id, done } => {
                        let Some(store) = weak.upgrade() else { break };
                        store.forget(&session_id);
                        store
                            .admission
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .failures
                            .remove(&session_id);
                        let _ = done.send(Ok(()));
                        continue;
                    }
                    Command::Close => break,
                    #[cfg(test)]
                    Command::Panic => panic!("injected unexpected Timeline writer exit"),
                };
                let outputs = |batch: &Pending| {
                    batch
                        .batch
                        .events
                        .iter()
                        .all(|record| output_row(record.event.kind.key()))
                };
                let mut deadline = last_round
                    .filter(|_| outputs(&first))
                    .map(|started| started + window);
                #[cfg(feature = "testing")]
                let waited = deadline;
                let mut pending = vec![first];
                loop {
                    let wait = deadline.map_or(Duration::ZERO, |deadline| {
                        deadline.saturating_duration_since(Instant::now())
                    });
                    match receiver.recv_timeout(wait) {
                        Ok(Command::Append(batch)) => {
                            deadline = deadline.filter(|_| outputs(&batch));
                            pending.push(batch);
                        }
                        Ok(command) => {
                            control = Some(command);
                            break;
                        }
                        Err(_) => break,
                    }
                }
                last_round = Some(Instant::now());
                let Some(store) = weak.upgrade() else { break };
                #[cfg(feature = "testing")]
                store.round_deadlines.lock().unwrap().push(waited);
                store.commit_round(pending);
            }
        });
        *store.worker.lock().unwrap() = Some(writer);
        store
    }
    /// A reader for one read call.
    fn reader(&self, request_bodies: RequestBodies) -> Reader {
        match request_bodies {
            RequestBodies::Rebuild => Reader::new(self.content_budget),
            RequestBodies::Unused => Reader::without_request_bodies(self.content_budget),
        }
    }
    /// One page of complete batches with rebuilt requests, retaining each stored
    /// record's `trace` and `batch_end` for SQLite-to-PostgreSQL import.
    pub(super) async fn read_stored_page(
        &self,
        key: &TimelineKey,
        after: u64,
        limit: usize,
        through: u64,
    ) -> Result<Vec<StoredEvent>> {
        if after > through {
            return Err(AgentError::InvalidInput("future Timeline cursor".into()));
        }
        if through > self.head(key).await? {
            return Err(AgentError::InvalidInput("future Timeline cursor".into()));
        }
        self.batch_end(key, through).await?;
        if after > 0 && after != through {
            self.batch_end(key, after).await?;
        }
        let mut end = through.min(after.saturating_add(limit as u64));
        if end <= after {
            return Ok(vec![]);
        }
        let mut next = after + 1;
        let mut events = vec![];
        let mut reader = self.reader(RequestBodies::Rebuild);
        while next <= end {
            let last = end.min(next.saturating_add(255));
            let page = read_range(&self.db, &mut reader, key, next..=last, false).await?;
            if page.len() as u64 != last - next + 1 {
                return Err(error("Timeline read contains a sequence gap"));
            }
            if last == end {
                end = page.last().unwrap().batch_end;
                if end < last || end > through {
                    return Err(error("invalid Timeline batch boundary"));
                }
            }
            events.extend(page);
            next = last + 1;
        }
        self.finish(reader);
        Ok(events)
    }
    /// Ends `reader`'s read call; feature `testing` counts its node loads.
    fn finish(&self, reader: Reader) {
        #[cfg(feature = "testing")]
        {
            let mut reader = reader;
            self.node_loads.lock().unwrap().add(reader.loads());
        }
        #[cfg(not(feature = "testing"))]
        drop(reader);
    }
    fn commit_round(&self, pending: Vec<Pending>) {
        let mut accepted = Vec::new();
        for mut entry in pending {
            let failure = self
                .admission
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .failures
                .get(&entry.batch.key.session_id)
                .cloned();
            if let Some(failure) = failure {
                entry.publish(Err(failure));
            } else {
                accepted.push(entry);
            }
        }
        let outcomes = self.db.commit_timeline_round(
            accepted.iter().map(|entry| &entry.batch),
            self.content_budget,
            self.memo_enabled,
            #[cfg(feature = "testing")]
            Some(&self.node_loads),
        );
        {
            let mut admission = self
                .admission
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (session, result) in &outcomes {
                if let Err(error) = result {
                    admission.failures.insert(session.clone(), error.clone());
                }
            }
        }
        for mut entry in accepted {
            #[cfg(feature = "testing")]
            testing::publication(&entry.batch.key, &entry.batch.events);
            entry.publish(outcomes[&entry.batch.key.session_id].clone());
        }
        self.db.checkpoint();
    }
    #[cfg(feature = "testing")]
    pub fn default_of(&self, session: &str) -> String {
        self.db
            .defaults
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session)
            .cloned()
            .unwrap_or_else(|| ROOT_BRANCH_ID.into())
    }
    fn forget(&self, session: &str) {
        self.db
            .defaults
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(session);
        self.db
            .timeline_memo
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(session);
    }
}

impl From<dim_agent_runtime::TimelineAppend> for TimelineBatch {
    fn from(batch: dim_agent_runtime::TimelineAppend) -> Self {
        Self {
            key: TimelineKey {
                session_id: batch.session_id,
                branch_id: batch.branch_id,
            },
            events: batch.events,
            #[cfg(test)]
            fault: None,
        }
    }
}

/// Runs a Session-inserting write through the admission's two phases
/// (#2204): the first transaction passes no output root, so a store whose
/// legacy index is empty inserts and commits in that one transaction without
/// a single filesystem probe. When the index is not empty the first
/// transaction reports it and rolls back unwritten, the output root resolves
/// outside the write lock and the connection mutex — the resolution walks the
/// filesystem — and a second transaction re-runs the authoritative conflict
/// lookup against it and the insertion together.
async fn write_with_output_root<W>(db: &Arc<SqliteStorage>, write: W) -> Result<()>
where
    W: Fn(&Connection, Option<&OutputRoot>) -> Result<bool> + Send + Sync + 'static,
{
    let write = Arc::new(write);
    let first = {
        let write = write.clone();
        db.run(move |connection| {
            let tx = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(error)?;
            let needs = write(&tx, None)?;
            if needs {
                return Ok(true);
            }
            tx.commit().map_err(error)?;
            Ok(false)
        })
        .await?
    };
    if !first {
        return Ok(());
    }
    let output_root = db.output_root.clone();
    let resolved = tokio::task::spawn_blocking(move || output_root_destinations(&output_root))
        .await
        .map_err(error)?;
    db.run(move |connection| {
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(error)?;
        if write(&tx, Some(&resolved))? {
            return Err(error(
                "the admission needed the output root after it was resolved",
            ));
        }
        tx.commit().map_err(error)
    })
    .await
}

impl SqliteStorage {
    pub(super) async fn batch_end(self: &Arc<Self>, key: TimelineKey, sequence: u64) -> Result<()> {
        if self.batch_end_at(key, sequence).await? > sequence {
            return Err(AgentError::InvalidInput(format!(
                "sequence {sequence} is inside an atomic batch"
            )));
        }
        Ok(())
    }
    pub(super) async fn batch_end_at(
        self: &Arc<Self>,
        key: TimelineKey,
        sequence: u64,
    ) -> Result<u64> {
        if sequence == 0 {
            return Ok(0);
        }
        let (session, branch) = (key.session_id, key.branch_id);
        let row = self
            .run_read(move |connection| {
                connection
                    .prepare_cached(
                        "SELECT last_sequence, COALESCE(CASE json_extract(body, '$.encoding') \
                               WHEN 'event' THEN json_extract(body, '$.record.batch_end') \
                               ELSE (SELECT json_extract(value, '$.batch_end') \
                                     FROM json_each(body, '$.records') \
                                     WHERE json_extract(value, '$.event.sequence') = ?3) \
                             END, last_sequence) \
                             FROM timeline_events \
                             WHERE session_id = ?1 AND branch_id = ?2 AND sequence <= ?3 \
                             ORDER BY sequence DESC LIMIT 1",
                    )
                    .map_err(error)?
                    .query_row(params![session, branch, sql_sequence(sequence)?], |row| {
                        Ok((read_sequence(row, 0)?, row.get::<_, i64>(1)?))
                    })
                    .optional()
                    .map_err(error)
            })
            .await?;
        let Some((_, end)) = row.filter(|(last, _)| *last >= sequence) else {
            return Err(error(format!("Timeline has no sequence {sequence}")));
        };
        sequence_value(end)
    }

    pub(super) async fn create_session(
        self: &Arc<Self>,
        session: String,
        config: SessionConfig,
    ) -> Result<()> {
        write_with_output_root(self, move |connection, root| {
            create_session(
                connection,
                root,
                &session,
                &config,
                None,
                SessionOrigin::Unknown,
            )
        })
        .await
    }
    pub(super) async fn session_config(
        self: &Arc<Self>,
        session: String,
    ) -> Result<Option<SessionConfig>> {
        self.run_read(move |connection| {
            let config: Option<String> = connection
                .query_row(
                    "SELECT config FROM agent_sessions WHERE session_id = ?1",
                    [&session],
                    |row| row.get(0),
                )
                .optional()
                .map_err(error)?;
            config
                .map(|config| serde_json::from_str(&config).map_err(error))
                .transpose()
        })
        .await
    }
    pub(super) async fn branches(self: &Arc<Self>, id: String) -> Result<Vec<StoredBranch>> {
        self.run_read(move |connection| directory_rows(connection, &id))
            .await
    }
    pub(super) async fn head(self: &Arc<Self>, key: TimelineKey) -> Result<u64> {
        self.run_read(move |connection| head(connection, &key))
            .await
    }

    pub(super) fn commit_timeline_round<'a>(
        &self,
        batches: impl Iterator<Item = &'a TimelineBatch>,
        content_budget: usize,
        memo_enabled: bool,
        #[cfg(feature = "testing")] node_loads: Option<&Mutex<codec::NodeLoads>>,
    ) -> BTreeMap<String, Result<()>> {
        let mut sessions = BTreeMap::<_, Vec<_>>::new();
        for batch in batches {
            sessions
                .entry(batch.key.session_id.clone())
                .or_default()
                .push(batch);
        }
        let mut memo = self
            .timeline_memo
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let writer = RoundWriter {
            db: self,
            memo: memo_enabled.then_some(&*memo),
            #[cfg(feature = "testing")]
            node_loads,
            content_budget,
        };
        let mut prepared = BTreeMap::new();
        let mut outcomes = BTreeMap::new();
        for (session, batches) in sessions {
            match writer_operation(|| writer.prepare(&session, &batches)) {
                Ok(encoding) => {
                    let default = self.default_for(&session, &batches);
                    prepared.insert(session, (batches, encoding, default));
                }
                Err(failure) => {
                    tracing::error!(db_path = %self.path.display(), adapter = "rust", phase = "prepare", pid = std::process::id(), %failure, "storage.transaction");
                    outcomes.insert(session, Err(failure));
                }
            }
        }
        if !prepared.is_empty() {
            let grouped =
                self.write_round_sessions(prepared.values().map(|(batches, encoding, default)| {
                    (batches.as_slice(), encoding, default.as_str())
                }));
            for (session, (batches, encoding, default)) in prepared {
                let result = if grouped.is_ok() {
                    Ok(())
                } else {
                    self.write_round_sessions(std::iter::once((
                        batches.as_slice(),
                        &encoding,
                        default.as_str(),
                    )))
                };
                if result.is_ok() {
                    self.defaults
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .insert(session.clone(), default);
                }
                if result.is_ok() && memo_enabled {
                    let branches = memo.entry(session.clone()).or_default();
                    for (branch, (sequence, request, refs)) in encoding.last {
                        branches.insert(
                            branch,
                            MemoEntry {
                                sequence,
                                request: Arc::downgrade(&request),
                                refs,
                            },
                        );
                    }
                }
                outcomes.insert(session, result);
            }
        }
        self.defaults
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|session, _| !outcomes.get(session).is_some_and(Result::is_err));
        memo.retain(|session, branches| {
            branches.retain(|_, entry| entry.request.strong_count() > 0);
            !branches.is_empty() && !outcomes.get(session).is_some_and(Result::is_err)
        });
        outcomes
    }
    /// The default branch `session`'s batches write on, for the catalog's recent
    /// activity: the cache's answer, then the moves and forks among the batches
    /// themselves, newest last, because those rows are not readable before the
    /// transaction commits. A Session the cache does not hold reads the fact the
    /// way restore does, once (design §5, §15).
    fn default_for(&self, session: &str, batches: &[&TimelineBatch]) -> String {
        let mut current = self
            .cached_default(session)
            .unwrap_or_else(|| ROOT_BRANCH_ID.into());
        for batch in batches {
            for record in &batch.events {
                match &record.event.kind {
                    EventKind::BranchDefault(data) => current = data.branch.clone(),
                    EventKind::SessionForked(_) => current = ROOT_BRANCH_ID.into(),
                    _ => {}
                }
            }
        }
        current
    }
    /// The default branch the cache holds for `session`; a Session it does not
    /// hold reads its newest `branch/default` or `session/forked` through the
    /// kind index and keeps the answer.
    fn cached_default(&self, session: &str) -> Option<String> {
        if let Some(default) = self
            .defaults
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session)
        {
            return Some(default.clone());
        }
        let guard = self
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let connection = guard.as_ref()?;
        let row: Option<(String, Option<String>)> = connection
            .query_row(
                "SELECT kind, json_extract(body, '$.record.event.data.branch') \
                 FROM timeline_events INDEXED BY timeline_events_by_kind \
                 WHERE session_id = ?1 AND branch_id = ?2 \
                 AND kind IN ('branch/default', 'session/forked') \
                 ORDER BY sequence DESC LIMIT 1",
                params![session, ROOT_BRANCH_ID],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .ok()
            .flatten();
        drop(guard);
        let default = match row {
            Some((kind, Some(branch))) if kind == "branch/default" => branch,
            Some(_) => ROOT_BRANCH_ID.into(),
            None => ROOT_BRANCH_ID.into(),
        };
        self.defaults
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(session.to_owned(), default.clone());
        Some(default)
    }
    fn write_round_sessions<'a>(
        &self,
        sessions: impl Iterator<Item = (&'a [&'a TimelineBatch], &'a Prepared, &'a str)>,
    ) -> Result<()> {
        let mut guard = self
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let connection = guard
            .as_mut()
            .ok_or_else(|| error("SQLite storage is closed"))?;
        transaction(connection, &self.path, sessions)
    }
}
struct RoundWriter<'a> {
    db: &'a SqliteStorage,
    memo: Option<&'a Memo>,
    #[cfg(feature = "testing")]
    node_loads: Option<&'a Mutex<codec::NodeLoads>>,
    content_budget: usize,
}
impl RoundWriter<'_> {
    /// Runs `step` with `reader` in connection holds of at most
    /// `NODE_LOADS_PER_HOLD` node loads until it returns a value; the
    /// writer's form of `holds`.
    fn hold<T>(
        &self,
        reader: &mut Reader,
        mut step: impl FnMut(&Connection, &mut Reader) -> Result<Option<T>>,
    ) -> Result<T> {
        loop {
            let guard = self
                .db
                .connection
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let connection = guard
                .as_ref()
                .ok_or_else(|| error("SQLite storage is closed"))?;
            reader.begin_hold();
            if let Some(value) = step(connection, reader)? {
                return Ok(value);
            }
        }
    }
    /// Prepares the request records of `session`'s batches, in order: each
    /// request's list against its previous request (§6.1 of the request
    /// storage design), and each request draft's against its record's
    /// request.
    fn prepare(&self, session: &str, batches: &[&TimelineBatch]) -> Result<Prepared> {
        let mut reader = Reader::new(self.content_budget);
        let mut round = Round::default();
        let mut prepared = Prepared {
            lists: Vec::with_capacity(batches.len()),
            content: vec![],
            last: BTreeMap::new(),
        };
        let result = (|| {
            for batch in batches {
                #[cfg(test)]
                if let Some(fault) = batch.fault {
                    fault("prepare");
                }
                let branch = &batch.key.branch_id;
                let mut lists = Vec::with_capacity(batch.events.len());
                for record in &batch.events {
                    let sequence = record.event.sequence;
                    if let EventKind::BranchCreate(data) = &record.event.kind {
                        let cut = match data.at {
                            BranchCreateAt::Sequence { sequence } => sequence,
                            BranchCreateAt::Create {} => sequence,
                        };
                        round
                            .created
                            .insert(data.branch.clone(), (branch.clone(), cut));
                    }
                    let Some(request) = codec::request(&record.event.kind) else {
                        lists.push(vec![]);
                        continue;
                    };
                    let previous = self.previous(
                        session,
                        branch,
                        sequence.saturating_sub(1),
                        request,
                        &round,
                        &mut reader,
                    )?;
                    let refs = self.encode_list(
                        session,
                        request,
                        previous.as_ref(),
                        &mut round,
                        &mut prepared.content,
                        &mut reader,
                    )?;
                    let event = Previous {
                        sequence,
                        values: Values::Written(request.clone()),
                        refs: refs.clone(),
                    };
                    let mut record_lists = vec![Some(refs.clone())];
                    for draft in codec::drafts(&record.trace) {
                        let list = codec::request(&draft.kind)
                            .map(|draft| {
                                self.encode_list(
                                    session,
                                    draft,
                                    Some(&event),
                                    &mut round,
                                    &mut prepared.content,
                                    &mut reader,
                                )
                            })
                            .transpose()?;
                        record_lists.push(list);
                    }
                    lists.push(record_lists);
                    prepared
                        .last
                        .insert(branch.clone(), (sequence, request.clone(), refs));
                    round
                        .requests
                        .entry(branch.clone())
                        .or_default()
                        .push(event);
                }
                prepared.lists.push(lists);
            }
            Ok(())
        })();
        #[cfg(feature = "testing")]
        if let Some(loads) = self.node_loads {
            let mut loads = loads.lock().unwrap();
            loads.encoded += prepared
                .content
                .iter()
                .filter(|row| row.kind == "node")
                .count();
            loads.add(reader.loads());
        }
        result.map(|()| prepared)
    }
    /// `request`'s list against `previous`: the common prefix keeps
    /// `previous`'s nodes, and the node before the first new message is
    /// found by stepping back from `previous`'s last node when the prefix
    /// is shorter than `previous`.
    fn encode_list(
        &self,
        session: &str,
        request: &ModelRequest,
        previous: Option<&Previous>,
        round: &mut Round,
        content: &mut Vec<ContentRow>,
        reader: &mut Reader,
    ) -> Result<ListReferences> {
        let keep = previous.map_or(0, |previous| codec::prefix(previous, request));
        let parent = match previous {
            Some(previous) if keep > 0 => {
                let mut address = previous
                    .refs
                    .list
                    .clone()
                    .ok_or_else(|| error("request list length mismatch"))?;
                let mut steps = previous.refs.length - keep;
                while steps > 0
                    && let Some(parent) = round.fresh.get(&address)
                {
                    address = parent
                        .clone()
                        .ok_or_else(|| error("request list length mismatch"))?;
                    steps -= 1;
                }
                if steps > 0 {
                    self.hold(reader, |connection, reader| {
                        while steps > 0 {
                            match reader.parent(connection, session, &address)? {
                                Some(parent) => address = parent,
                                None => return Ok(None),
                            }
                            steps -= 1;
                        }
                        Ok(Some(()))
                    })?;
                }
                Some(address)
            }
            _ => None,
        };
        codec::encode_list(request, keep, parent, previous, content, &mut round.fresh)
    }
    /// The previous request of a request on `branch` (§6.1 of the request
    /// storage design): the last request through `through` on `branch`,
    /// else through the cut on each ancestor in turn. Earlier records of
    /// the round come first, then the memo, then the store, whose request
    /// values are proved from `request`'s addresses or rebuilt from its
    /// list in bounded holds. A v16 row has no list to share, so it gives
    /// no previous request.
    fn previous(
        &self,
        session: &str,
        branch: &str,
        through: u64,
        request: &Arc<ModelRequest>,
        round: &Round,
        reader: &mut Reader,
    ) -> Result<Option<Previous>> {
        let (mut branch, mut through) = (branch.to_owned(), through);
        let mut visited = BTreeSet::new();
        loop {
            if !visited.insert(branch.clone()) {
                return Err(error("branch directory cycle"));
            }
            if let Some(previous) = round.requests.get(&branch).and_then(|requests| {
                requests
                    .iter()
                    .rev()
                    .find(|previous| previous.sequence <= through)
            }) {
                return Ok(Some(previous.clone()));
            }
            if let Some(memo) = self.memo
                && let Some(entry) = memo.get(session).and_then(|branches| branches.get(&branch))
                && entry.sequence <= through
                && let Some(request) = entry.request.upgrade()
            {
                return Ok(Some(Previous {
                    sequence: entry.sequence,
                    values: Values::Written(request),
                    refs: entry.refs.clone(),
                }));
            }
            let (found, parent) = self.hold(reader, |connection, _| {
                let found: Option<(u64, String)> = connection
                    .prepare_cached("SELECT sequence, body FROM timeline_events WHERE session_id = ?1 AND branch_id = ?2 AND sequence <= ?3 AND kind IN ('context/prepare', 'model/call') ORDER BY sequence DESC LIMIT 1")
                    .map_err(error)?
                    .query_row(params![session, branch, sql_sequence(through)?], |row| {
                        Ok((read_sequence(row, 0)?, row.get(1)?))
                    })
                    .optional()
                    .map_err(error)?;
                if found.is_some() {
                    return Ok(Some((found, None)));
                }
                let parent = match round.created.get(&branch) {
                    Some(parent) => Some(parent.clone()),
                    None => {
                        let info: String = connection
                            .query_row(
                                "SELECT info FROM timeline_branches WHERE session_id = ?1 AND branch_id = ?2",
                                params![session, branch],
                                |row| row.get(0),
                            )
                            .map_err(error)?;
                        let info: BranchRecord = serde_json::from_str(&info).map_err(error)?;
                        match (info.parent, info.branch_point) {
                            (Some(parent), Some(cut)) => Some((parent, cut)),
                            (None, None) => None,
                            _ => return Err(error("invalid branch directory")),
                        }
                    }
                };
                Ok(Some((None, parent)))
            })?;
            if let Some((sequence, body)) = found {
                let Row::Event { record } = serde_json::from_str(&body).map_err(error)? else {
                    return Err(error("request row is an output row"));
                };
                let Some(refs) = record.list()?.cloned() else {
                    return Ok(None);
                };
                if codec::matches_list(request, &refs)? {
                    return Ok(Some(Previous {
                        sequence,
                        values: Values::Written(request.clone()),
                        refs,
                    }));
                }
                return self
                    .hold(reader, |connection, reader| {
                        reader.previous(connection, session, sequence, &refs)
                    })
                    .map(Some);
            }
            match parent {
                Some((parent, cut)) => (branch, through) = (parent, cut),
                None => return Ok(None),
            }
        }
    }
}
impl SqliteTimelineStore {
    #[cfg(test)]
    fn rollback_creation(&self, session_id: &str, fault: Option<fn()>) -> Result<()> {
        self.forget(session_id);
        let mut guard = self
            .db
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let connection = guard
            .as_mut()
            .ok_or_else(|| error("SQLite storage is closed"))?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(error)?;
        let released = files::release(&tx, session_id).map_err(error)?;
        for table in [
            "timeline_output_ids",
            "timeline_member_roots",
            "timeline_member_origins",
            "timeline_member_terminals",
            "timeline_member_nodes",
            "timeline_text",
            "timeline_text_tails",
            "timeline_snapshots",
            "timeline_events",
            "timeline_branches",
            "timeline_content",
            "session_grants",
            "session_output_owners",
            "session_worktrees",
            "session_metadata",
            "session_catalog",
            "session_owners",
            "agent_sessions",
        ] {
            tx.execute(
                &format!("DELETE FROM {table} WHERE session_id=?1"),
                [session_id],
            )
            .map_err(error)?;
        }
        #[cfg(test)]
        if let Some(fault) = fault {
            fault();
        }
        tx.commit().map_err(error)?;
        drop(guard);
        self.db.checkpoint();
        if released > 0 {
            self.sweep_files.notify_one();
        }
        self.admission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .failures
            .remove(session_id);
        Ok(())
    }
    pub async fn close(self: &Arc<Self>) -> Result<()> {
        let mut receiver = {
            let mut closing = self.closing.lock().unwrap();
            closing
                .get_or_insert_with(|| {
                    let (sender, receiver) = tokio::sync::watch::channel(None);
                    let mut admission = self
                        .admission
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    admission.closed = true;
                    let requested = admission.sender.send(Command::Close).map_err(error);
                    let worker = self.worker.lock().unwrap().take();
                    let owned = self.clone();
                    tokio::spawn(async move {
                        let result = match worker {
                            Some(worker) => tokio::task::spawn_blocking(move || {
                                worker.join().map_err(|_| error("Timeline writer panicked"))
                            })
                            .await
                            .map_err(error)
                            .and_then(|result| result)
                            .and(requested),
                            None => requested,
                        };
                        owned
                            .db
                            .timeline_memo
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .clear();
                        sender.send_replace(Some(result));
                        drop(owned);
                    });
                    receiver
                })
                .clone()
        };
        loop {
            if let Some(result) = receiver.borrow().clone() {
                return result;
            }
            receiver.changed().await.map_err(error)?;
        }
    }
}

/// The newest turn at a watermark and the first event a window over it must
/// include: the turn start, or an input the turn consumed when that is older
/// (session-history-window §4.2).
#[derive(Debug, Clone, Copy)]
pub struct TurnWindow {
    /// `None` when the branch has no `turn/start` at or below the watermark.
    pub turn_start: Option<u64>,
    /// The window's first sequence, always a batch start. `1` without a turn.
    pub window_start: u64,
}

#[derive(Clone)]
pub(super) enum SessionBackend {
    Sqlite(Arc<SqliteTimelineStore>),
    Postgres(Arc<PostgresTimelineStore>),
}

/// Session directory service; Agent hosting owns the profile and owner meaning.
#[derive(Clone)]
pub struct SessionStore {
    pub(super) backend: SessionBackend,
    binding: Arc<TimelineStoreBinding>,
    /// The file steps on the Session's resource node: Session files and the
    /// command output a delete removes.
    files: files::Files,
    /// Title metadata (S5b): its one writer.
    pub(super) titles: Titles,
    /// Serializes output ownership across Sessions: a delete's shared-owner
    /// check, removal and row deletion, and a fork's copy of the output rows,
    /// so a fork either copies before the removal or sees no rows (ADR 013 D4).
    /// A worktree removal holds it for its checks and the registration of its
    /// path, not for the deletion itself.
    ownership: Arc<tokio::sync::Mutex<()>>,
    /// The normalized directories a worktree removal is deleting now. A
    /// removal registers its path under the ownership lock and clears it when
    /// the deletion returns, so the path stays refused for the whole deletion
    /// while unrelated work proceeds. Only memory holds it: a process that dies
    /// mid-removal leaves a partly deleted directory, which the same removal
    /// removes again.
    deleting: Arc<Mutex<HashSet<PathBuf>>>,
}

/// A path a removal registered as being deleted. The removal's own task owns
/// this: dropping it is what clears the path, so dropping a caller that waits
/// for the removal does not clear it early.
struct Deleting {
    store: SessionStore,
    path: PathBuf,
}

/// A worktree removal's outcome: the store checks, or the caller's deletion
/// step, which keeps its own error category.
pub(crate) enum RemovalError<E> {
    Store(AgentError),
    Step(E),
}

impl Drop for Deleting {
    fn drop(&mut self) {
        self.store
            .deleting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.path);
    }
}

/// A Session's verified subtree in one recorded worktree. The association
/// survives close, is removed by deletion, and is not copied by a fork.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeUsage {
    pub session_id: String,
    pub subtree: PathBuf,
}

/// A recorded worktree directory and the time its last association was
/// written or removed. `None` is a store that recorded the directory before
/// the column existed; the time is advisory, not a proof of use.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeDirectoryRecord {
    pub directory: WorktreeDirectory,
    pub last_used_at_ms: Option<i64>,
}

/// The directory a Session creation records in its own transaction, with the
/// subtree the new Session starts in and the canonical source workspace the
/// creation started from.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreparedWorktree {
    pub directory: WorktreeDirectory,
    pub subtree: PathBuf,
    pub source: PathBuf,
}

/// A Session's recorded managed-worktree creation: the directory's Git common
/// directory and root, and the canonical source workspace the creation started
/// from. Only a managed creation records a source; a discovery association
/// records none and has no origin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeOrigin {
    pub session_id: String,
    pub repository: PathBuf,
    pub root: PathBuf,
    pub source: PathBuf,
}

#[rutis::service(name = "store")]
impl SessionStore {
    /// `ctx` is SessionStore's own context, from which each file step reads
    /// the node's FileStorage; `files_root` is the FileStorage root of the
    /// database directory.
    #[rutis::service(skip)]
    pub fn new(db: Arc<SqliteStorage>, ctx: Ctx, files_root: usize) -> Self {
        let timeline = SqliteTimelineStore::new(db.clone());
        let files = files::Files::new(db, ctx.clone(), files_root, timeline.sweep_files.clone());
        Self::assemble(SessionBackend::Sqlite(timeline), files, ctx)
    }

    fn with_postgres(
        local: Arc<SqliteStorage>,
        pg: Arc<PostgresStorage>,
        ctx: Ctx,
        root: usize,
    ) -> Self {
        let timeline = PostgresTimelineStore::new(pg.clone());
        let files =
            files::Files::with_postgres(local, pg, ctx.clone(), root, timeline.sweep_files.clone());
        Self::assemble(SessionBackend::Postgres(timeline), files, ctx)
    }

    fn assemble(backend: SessionBackend, files: files::Files, ctx: Ctx) -> Self {
        let binding = TimelineStoreBinding::new(match &backend {
            SessionBackend::Sqlite(store) => store.clone(),
            SessionBackend::Postgres(store) => store.clone(),
        });
        binding.install(&ctx);
        let titles = Titles::new(ctx);
        Self {
            backend,
            binding,
            files,
            titles,
            ownership: Arc::new(tokio::sync::Mutex::new(())),
            deleting: Arc::new(Mutex::new(HashSet::new())),
        }
    }
    #[rutis::service(skip)]
    pub fn timeline_store(&self) -> Arc<TimelineStoreBinding> {
        self.binding.clone()
    }

    #[cfg(feature = "testing")]
    #[rutis::service(skip)]
    pub fn file_writer_generation(&self) -> &str {
        self.files.generation()
    }

    /// Native query counters for product-flow verification.
    #[cfg(feature = "testing")]
    #[rutis::service(skip)]
    pub fn timeline_diagnostics(&self) -> &SqliteTimelineStore {
        match &self.backend {
            SessionBackend::Sqlite(timeline) => timeline,
            SessionBackend::Postgres(_) => {
                panic!("SQLite diagnostics require a SQLite Session store")
            }
        }
    }
    /// Adds a canonical user grant for `session_id`. The caller resolves
    /// `path`; a write grant is not downgraded by a later read grant, and a
    /// read grant may become write.
    pub async fn add_grant(
        &self,
        session_id: &str,
        path: PathBuf,
        kind: GrantKind,
        mode: GrantMode,
    ) -> Result<()> {
        let id = session_id.to_owned();
        let path = path.to_string_lossy().into_owned();
        let kind = match kind {
            GrantKind::File => "file",
            GrantKind::Dir => "dir",
        };
        let mode = match mode {
            GrantMode::Read => "read",
            GrantMode::Write => "write",
        };
        let sqlite = match &self.backend {
            SessionBackend::Postgres(t) => return t.db.add_grant(&id, &path, kind, mode).await,
            SessionBackend::Sqlite(t) => &t.db,
        };
        sqlite.run(move |connection| {
                connection
                    .execute(
                        "INSERT INTO session_grants (session_id, path, kind, mode) VALUES (?1, ?2, ?3, ?4) \
                         ON CONFLICT(session_id, path) DO UPDATE SET kind=excluded.kind, \
                         mode=CASE WHEN session_grants.mode='write' THEN 'write' ELSE excluded.mode END",
                        params![id, path, kind, mode],
                    )
                    .map_err(error)?;
                Ok(())
            })
            .await
    }
    /// Removes the grant at the canonical `path`; the caller resolves it the
    /// same way `add_grant` does.
    pub async fn remove_grant(&self, session_id: &str, path: PathBuf) -> Result<()> {
        let id = session_id.to_owned();
        let path = path.to_string_lossy().into_owned();
        let sqlite = match &self.backend {
            SessionBackend::Postgres(t) => return t.db.remove_grant(&id, &path).await,
            SessionBackend::Sqlite(t) => &t.db,
        };
        sqlite
            .run(move |connection| {
                connection
                    .execute(
                        "DELETE FROM session_grants WHERE session_id=?1 AND path=?2",
                        params![id, path],
                    )
                    .map_err(error)?;
                Ok(())
            })
            .await
    }
    /// Writes the Session's reply language into its config record as one JSON
    /// member; the rest of the record is unchanged. A missing Session is
    /// `Closed`.
    #[rutis::service(skip)]
    pub async fn set_session_tool_mode(
        &self,
        session_id: &str,
        mode: dim_agent_runtime::ToolMode,
    ) -> Result<()> {
        let session = session_id.to_owned();
        let sqlite = match &self.backend {
            SessionBackend::Postgres(t) => {
                return t
                    .db
                    .set_config_field(
                        &session,
                        "toolMode",
                        (!mode.is_normal()).then_some(mode.as_str()),
                    )
                    .await;
            }
            SessionBackend::Sqlite(t) => &t.db,
        };
        sqlite
            .run(move |connection| {
                let changed = if mode.is_normal() {
                    connection.execute(
                        "UPDATE agent_sessions SET config = json_remove(config, '$.toolMode') \
                         WHERE session_id = ?1",
                        params![&session],
                    )
                } else {
                    connection.execute(
                        "UPDATE agent_sessions SET config = json_set(config, '$.toolMode', ?2) \
                         WHERE session_id = ?1",
                        params![&session, mode.as_str()],
                    )
                }
                .map_err(error)?;
                if changed != 1 {
                    return Err(AgentError::Closed(session));
                }
                Ok(())
            })
            .await
    }
    pub async fn set_session_language(
        &self,
        session_id: &str,
        language: Option<ReplyLanguage>,
    ) -> Result<()> {
        let session = session_id.to_owned();
        let sqlite = match &self.backend {
            SessionBackend::Postgres(t) => {
                return t
                    .db
                    .set_config_field(
                        &session,
                        "language",
                        language.as_ref().map(|value| value.code()),
                    )
                    .await;
            }
            SessionBackend::Sqlite(t) => &t.db,
        };
        sqlite
            .run(move |connection| {
                let changed = match language {
                    Some(language) => connection.execute(
                        "UPDATE agent_sessions SET config = json_set(config, '$.language', ?2) \
                         WHERE session_id = ?1",
                        params![&session, language.code()],
                    ),
                    None => connection.execute(
                        "UPDATE agent_sessions SET config = json_remove(config, '$.language') \
                         WHERE session_id = ?1",
                        params![&session],
                    ),
                }
                .map_err(error)?;
                if changed != 1 {
                    return Err(AgentError::Closed(session));
                }
                Ok(())
            })
            .await
    }
    pub async fn grants(&self, session_id: &str) -> Result<Vec<SessionGrant>> {
        let id = session_id.to_owned();
        let sqlite = match &self.backend {
            SessionBackend::Postgres(t) => return t.db.grants(&id).await,
            SessionBackend::Sqlite(t) => &t.db,
        };
        sqlite.run_read(move |connection| {
                let mut query = connection
                    .prepare("SELECT path, kind, mode FROM session_grants WHERE session_id=?1 ORDER BY path")
                    .map_err(error)?;
                let rows = query
                    .query_map([id], |row| {
                        let path: String = row.get(0)?;
                        let kind: String = row.get(1)?;
                        let mode: String = row.get(2)?;
                        Ok((path, kind, mode))
                    })
                    .map_err(error)?;
                let mut grants = Vec::new();
                for row in rows {
                    let (path, kind, mode) = row.map_err(error)?;
                    grants.push(SessionGrant {
                        path: PathBuf::from(path),
                        kind: if kind == "file" { GrantKind::File } else { GrantKind::Dir },
                        mode: if mode == "write" { GrantMode::Write } else { GrantMode::Read },
                    });
                }
                Ok(grants)
            })
            .await
    }
    /// ADR 013 D2: records `path` as output owned by `session_id` before the
    /// tool result hands it to the model. A repeated path is a no-op; a
    /// missing Session fails.
    #[rutis::service(skip)]
    pub async fn register(&self, session_id: &str, path: PathBuf) -> Result<()> {
        self.files
            .register(session_id.to_owned(), path)
            .await
            .map_err(error)
    }
    /// ADR 013 D3: whether `session_id` owns the resolved `path` through
    /// either ownership table.
    #[rutis::service(skip)]
    pub async fn owns(&self, session_id: &str, path: PathBuf) -> Result<bool> {
        self.files
            .owns(session_id.to_owned(), path)
            .await
            .map_err(error)
    }
    /// ADR 013 D3: the Session file directories and output paths the Session
    /// owns.
    #[rutis::service(skip)]
    pub async fn owned_paths(&self, session_id: &str) -> Result<Vec<PathBuf>> {
        self.files
            .owned_paths(session_id.to_owned())
            .await
            .map_err(error)
    }
    /// One Session's stored creation origin and leader link, for an attach
    /// reply (#557): one row of `agent_sessions`, no config decode, no history
    /// and no lease.
    pub async fn creation_record(
        &self,
        session_id: &str,
    ) -> Result<(SessionOrigin, Option<String>)> {
        let id = session_id.to_owned();
        let sqlite = match &self.backend {
            SessionBackend::Postgres(t) => return t.db.creation_record(&id).await,
            SessionBackend::Sqlite(t) => &t.db,
        };
        sqlite
            .run_read(move |connection| {
                let (text, parent): (String, Option<String>) = connection
                    .query_row(
                        "SELECT origin, leader_session_id FROM agent_sessions WHERE session_id=?1",
                        [&id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()
                    .map_err(error)?
                    .ok_or_else(|| AgentError::Closed(id))?;
                Ok((origin_from_stored(&text)?, parent))
            })
            .await
    }
    /// The Agent that owns a stored Session, read from `session_owners`,
    /// which its delete removes with the Session's other rows. Agents reads
    /// it before a delete, for the notice of a Session this process never
    /// loaded (EventHub §9.1).
    pub async fn owner(&self, id: &str) -> Result<Option<String>> {
        let id = id.to_owned();
        let sqlite = match &self.backend {
            SessionBackend::Postgres(t) => return t.db.owner(&id).await,
            SessionBackend::Sqlite(t) => &t.db,
        };
        sqlite
            .run_read(move |connection| {
                connection
                    .query_row(
                        "SELECT agent_id FROM session_owners WHERE session_id=?1",
                        [&id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(error)
            })
            .await
    }
    pub async fn has_records(&self, id: &str) -> Result<bool> {
        let id = id.to_owned();
        let sqlite = match &self.backend {
            SessionBackend::Postgres(t) => return t.db.has_records(&id).await,
            SessionBackend::Sqlite(t) => &t.db,
        };
        sqlite
            .run_read(move |connection| {
                connection
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM agent_sessions WHERE session_id=?1) \
                 OR EXISTS(SELECT 1 FROM session_owners WHERE session_id=?1) \
                 OR EXISTS(SELECT 1 FROM timeline_branches WHERE session_id=?1) \
                 OR EXISTS(SELECT 1 FROM timeline_events WHERE session_id=?1) \
                 OR EXISTS(SELECT 1 FROM timeline_content WHERE session_id=?1)",
                        [id],
                        |row| row.get(0),
                    )
                    .map_err(error)
            })
            .await
    }
    /// The storage steps of `session.delete` ([S5c §3.2](../../../../docs/design/appserver/session-deletion-and-fork.md#32-sequence)),
    /// once Agents has closed the Session: its output directories go first,
    /// durably (ADR 013 D4), then the rows that make it visible in one
    /// transaction and its Timeline rows in bounded ones, the operation a
    /// creation rollback runs, then the Session-file sweep is scheduled for
    /// the files it released. Nothing of the Session is read, so a damaged one
    /// goes too, and an unknown id has nothing to remove. A failure before the
    /// first commit leaves every row. The
    /// output removal's last-owner guard is scoped to this database: a
    /// directory another database's Session uses belongs to that database.
    /// Rejects an `id` that is not one path component (D3). Returns whether
    /// this database had rows of the id.
    pub async fn delete_session(&self, id: &str) -> Result<bool> {
        dim_agent_runtime::check_session_id(id)?;
        let _ownership = self.ownership.lock().await;
        let stored = self.has_records(id).await?;
        if stored {
            self.files.remove_output(id).await?;
        }
        let sqlite = match &self.backend {
            SessionBackend::Postgres(timeline) => {
                timeline.release_session(id).await?;
                let removed = timeline.db.delete_owned_session(id).await?;
                timeline.sweep_files.notify_one();
                return Ok(removed);
            }
            SessionBackend::Sqlite(timeline) => timeline,
        };
        Self::touch_worktree_directories(&sqlite.db, id).await?;
        let session = id.to_owned();
        sqlite
            .db
            .run(move |connection| {
                connection
                    .execute(
                        "UPDATE session_launch_keys SET published=1 WHERE session_id=?1",
                        [session],
                    )
                    .map_err(error)?;
                Ok(())
            })
            .await?;
        sqlite.rollback_session(id).await?;
        sqlite.sweep_files.notify_one();
        Ok(stored)
    }

    /// Marks the directories a Session associated as used at its deletion.
    /// The association is about to go, so this is the last evidence of use a
    /// prune can age a candidate by; a directory it never associated is not
    /// touched. The caller holds the ownership lock.
    async fn touch_worktree_directories(db: &Arc<SqliteStorage>, session_id: &str) -> Result<()> {
        let session = session_id.to_owned();
        let now = sql_sequence(dim_agent_runtime::core::unix_millis())?;
        db.run(move |connection| {
            connection
                .execute(
                    "UPDATE worktree_directories SET last_used_at_ms=?1 \
                         WHERE (repository, root) IN \
                         (SELECT repository, root FROM session_worktrees WHERE session_id=?2)",
                    params![now, session],
                )
                .map_err(error)?;
            Ok(())
        })
        .await
    }
    /// The prepare step of `session.fork`; the ownership lock keeps this copy
    /// and a delete's output removal apart. [`SqliteTimelineStore::fork_session`]
    /// copies the rows and writes `config`, the source record's text the
    /// caller read, into the fork's record unchanged. A workspace the text
    /// names that is being removed refuses the fork.
    pub async fn fork_session(
        &self,
        source: &str,
        fork: &str,
        at: u64,
        config: &str,
    ) -> Result<()> {
        dim_agent_runtime::check_session_id(source)?;
        dim_agent_runtime::check_session_id(fork)?;
        dim_agent_runtime::check_new_session_id(fork)?;
        let _ownership = self.ownership.lock().await;
        if let Some(cwd) = config_cwd(config) {
            self.reject_deletion(&cwd).await?;
        }
        match &self.backend {
            SessionBackend::Sqlite(t) => t.fork_session(source, fork, at, config).await,
            SessionBackend::Postgres(t) => t.db.fork_session(source, fork, at, config).await,
        }
    }
    /// The source record's configuration text, for a caller that copies it
    /// into another record: parsing and re-serializing would change bytes.
    pub async fn session_config_text(&self, session_id: &str) -> Result<Option<String>> {
        match &self.backend {
            SessionBackend::Sqlite(t) => t.session_config_text(session_id).await,
            SessionBackend::Postgres(t) => t.db.session_config_text(session_id).await,
        }
    }
    #[expect(
        clippy::too_many_arguments,
        reason = "one parameter per field the owned Session is created with"
    )]
    pub async fn create_owned_session(
        &self,
        session_id: &str,
        config: &SessionConfig,
        agent_id: &str,
        protocol_version: u32,
        leader: Option<String>,
        origin: SessionOrigin,
        worktree: Option<PreparedWorktree>,
    ) -> Result<()> {
        self.create_owned_session_with_launch(
            session_id,
            config,
            agent_id,
            protocol_version,
            leader.as_deref(),
            origin,
            worktree,
            None,
        )
        .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the owner signature mirrors the fields the Session is created with"
    )]
    pub(crate) async fn create_owned_session_with_launch(
        &self,
        session_id: &str,
        config: &SessionConfig,
        agent_id: &str,
        protocol_version: u32,
        leader: Option<&str>,
        origin: SessionOrigin,
        worktree: Option<PreparedWorktree>,
        launch: Option<LaunchKeyInput>,
    ) -> Result<()> {
        dim_agent_runtime::check_session_id(session_id)?;
        dim_agent_runtime::check_new_session_id(session_id)?;
        let session = session_id.to_owned();
        let config = config.clone();
        let agent = agent_id.to_owned();
        let leader = leader.map(str::to_owned);
        let _ownership = self.ownership.lock().await;
        self.reject_deletion(Path::new(&config.cwd)).await?;
        if !tokio::fs::metadata(&config.cwd)
            .await
            .map(|metadata| metadata.is_dir())
            .unwrap_or(false)
        {
            return Err(AgentError::InvalidInput(format!(
                "the Session workspace {} no longer exists",
                config.cwd
            )));
        }
        let worktree = worktree
            .map(
                |PreparedWorktree {
                     directory,
                     subtree,
                     source,
                 }|
                 -> Result<(String, String, String, String, i64)> {
                    let repository = stored_worktree_path(&directory.repository)?.to_owned();
                    let root = stored_worktree_path(&directory.root)?.to_owned();
                    if !subtree.starts_with(&directory.root) {
                        return Err(error(
                            "the inherited subtree must be inside the worktree root",
                        ));
                    }
                    let subtree = stored_worktree_path(&subtree)?.to_owned();
                    let source = stored_worktree_path(&source)?.to_owned();
                    let now = sql_sequence(dim_agent_runtime::core::unix_millis())?;
                    Ok((repository, root, subtree, source, now))
                },
            )
            .transpose()?;
        let sqlite = match &self.backend {
            SessionBackend::Postgres(t) => {
                return t
                    .db
                    .create_owned(
                        &session,
                        &config,
                        &agent,
                        protocol_version,
                        leader.as_deref(),
                        origin,
                        worktree.as_ref(),
                        launch.as_ref(),
                    )
                    .await;
            }
            SessionBackend::Sqlite(t) => &t.db,
        };
        write_with_output_root(sqlite, move |connection, output_root| {
            if create_session(
                connection,
                output_root,
                &session,
                &config,
                leader.as_deref(),
                origin,
            )? {
                return Ok(true);
            }
            connection
                .execute(
                    "INSERT INTO session_owners VALUES (?1, ?2, ?3)",
                    params![session, agent, protocol_version],
                )
                .map_err(error)?;
            if let Some((repository, root, subtree, source, now)) = &worktree {
                connection
                    .execute(
                        "INSERT INTO worktree_directories (repository, root, last_used_at_ms) \
                         VALUES (?1, ?2, ?3) ON CONFLICT (repository, root) \
                         DO UPDATE SET last_used_at_ms=excluded.last_used_at_ms",
                        params![repository, root, now],
                    )
                    .map_err(error)?;
                connection
                    .execute(
                        "INSERT INTO session_worktrees (session_id, repository, root, subtree, source_cwd) \
                         VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT (session_id, repository, root) \
                         DO UPDATE SET subtree=excluded.subtree, source_cwd=excluded.source_cwd",
                        params![session, repository, root, subtree, source],
                    )
                    .map_err(error)?;
            }
            if let Some(launch) = &launch {
                record_launch_key(
                    connection,
                    &launch.launch_id,
                    &launch.fingerprint,
                    &session,
                    &launch.policy,
                    launch.worktree.as_deref(),
                    launch.reserved_at_ms,
                    sql_sequence(dim_agent_runtime::core::unix_millis())?,
                )?;
            }
            Ok(false)
        })
        .await
    }
    /// Atomically records a Git-verified directory and its Session association.
    /// Paths must be canonical absolute UTF-8 paths and `subtree` must be inside
    /// the root. Repeated calls replace this Session's subtree. A missing or
    /// deleted Session fails as Closed; failure changes neither record.
    pub async fn associate_worktree(
        &self,
        session_id: &str,
        directory: WorktreeDirectory,
        subtree: PathBuf,
    ) -> Result<()> {
        let repository = stored_worktree_path(&directory.repository)?.to_owned();
        let root = stored_worktree_path(&directory.root)?.to_owned();
        let subtree_text = stored_worktree_path(&subtree)?.to_owned();
        if !subtree.starts_with(&directory.root) {
            return Err(error(
                "the inherited subtree must be inside the worktree root",
            ));
        }
        let _ownership = self.ownership.lock().await;
        self.reject_deletion(&directory.root).await?;
        if !tokio::fs::metadata(&directory.root)
            .await
            .map(|metadata| metadata.is_dir())
            .unwrap_or(false)
        {
            return Err(AgentError::InvalidInput(
                "the worktree root no longer exists".into(),
            ));
        }
        let session = session_id.to_owned();
        let now = sql_sequence(dim_agent_runtime::core::unix_millis())?;
        let sqlite = match &self.backend {
            SessionBackend::Postgres(t) => {
                return t
                    .db
                    .associate_worktree(&session, &repository, &root, &subtree_text, now)
                    .await;
            }
            SessionBackend::Sqlite(t) => &t.db,
        };
        sqlite
            .run(move |connection| {
                let tx = connection
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(error)?;
                let exists: bool = tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM agent_sessions WHERE session_id=?1)",
                        [&session],
                        |row| row.get(0),
                    )
                    .map_err(error)?;
                if !exists {
                    return Err(AgentError::Closed(session));
                }
                tx.execute(
                    "INSERT INTO worktree_directories (repository, root, last_used_at_ms) \
                     VALUES (?1, ?2, ?3) ON CONFLICT (repository, root) \
                     DO UPDATE SET last_used_at_ms=excluded.last_used_at_ms",
                    params![repository, root, now],
                )
                .map_err(error)?;
                tx.execute(
                    "INSERT INTO session_worktrees (session_id, repository, root, subtree) \
                     VALUES (?1, ?2, ?3, ?4) ON CONFLICT (session_id, repository, root) \
                     DO UPDATE SET subtree=excluded.subtree",
                    params![session, repository, root, subtree_text],
                )
                .map_err(error)?;
                tx.commit().map_err(error)
            })
            .await
    }

    /// Lists recorded directories, including those with no Session association.
    /// The result is not a Git inventory or authority to delete any directory.
    pub async fn worktree_directories(&self) -> Result<Vec<WorktreeDirectoryRecord>> {
        let sqlite = match &self.backend {
            SessionBackend::Postgres(t) => return t.db.worktree_directories().await,
            SessionBackend::Sqlite(t) => &t.db,
        };
        sqlite.run_read(|connection| {
                connection
                    .prepare("SELECT repository, root, last_used_at_ms FROM worktree_directories ORDER BY repository, root")
                    .map_err(error)?
                    .query_map([], |row| {
                        Ok(WorktreeDirectoryRecord {
                            directory: WorktreeDirectory {
                                repository: PathBuf::from(row.get::<_, String>(0)?),
                                root: PathBuf::from(row.get::<_, String>(1)?),
                            },
                            last_used_at_ms: row.get(2)?,
                        })
                    })
                    .map_err(error)?
                    .collect::<rusqlite::Result<_>>()
                    .map_err(error)
            })
            .await
    }

    /// The stored Sessions whose workspace is `root` or lies under it,
    /// including those that are not loaded. A management operation re-checks
    /// this under the ownership lock before it removes a directory.
    pub async fn sessions_under_workspace(&self, root: &Path) -> Result<Vec<String>> {
        let sqlite = match &self.backend {
            SessionBackend::Postgres(t) => return t.db.sessions_under_workspace(root).await,
            SessionBackend::Sqlite(t) => &t.db,
        };
        let root = root.to_path_buf();
        sqlite
            .run_read(move |connection| {
                let mut statement = connection
                    .prepare("SELECT session_id, cwd FROM session_catalog")
                    .map_err(error)?;
                let rows = statement
                    .query_map([], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })
                    .map_err(error)?;
                let mut sessions = Vec::new();
                for row in rows {
                    let (session, cwd) = row.map_err(error)?;
                    if Path::new(&cwd).starts_with(&root) {
                        sessions.push(session);
                    }
                }
                sessions.sort();
                Ok(sessions)
            })
            .await
    }

    /// Deletes a directory record after its worktree was removed, or after
    /// its root was verified missing. Refuses while any Session association
    /// remains, so the non-cascading foreign key stays satisfied, and while a
    /// removal is deleting the same path; the caller re-checks under the same
    /// ownership lock before its Git removal. Returns whether this database
    /// had the record.
    pub async fn remove_worktree_directory(&self, directory: WorktreeDirectory) -> Result<bool> {
        let repository = stored_worktree_path(&directory.repository)?.to_owned();
        let root = stored_worktree_path(&directory.root)?.to_owned();
        let _ownership = self.ownership.lock().await;
        self.reject_deletion(Path::new(&root)).await?;
        self.forget_worktree(repository, root).await
    }

    async fn forget_worktree(&self, repository: String, root: String) -> Result<bool> {
        let sqlite = match &self.backend {
            SessionBackend::Postgres(t) => {
                return t.db.remove_worktree_directory(&repository, &root).await;
            }
            SessionBackend::Sqlite(t) => &t.db,
        };
        sqlite
            .run(move |connection| {
                let tx = connection
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(error)?;
                let used: bool = tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM session_worktrees \
                         WHERE repository=?1 AND root=?2)",
                        params![repository, root],
                        |row| row.get(0),
                    )
                    .map_err(error)?;
                if used {
                    return Err(AgentError::InUse(
                        "the worktree directory still has Session associations".into(),
                    ));
                }
                let removed = tx
                    .execute(
                        "DELETE FROM worktree_directories WHERE repository=?1 AND root=?2",
                        params![repository, root],
                    )
                    .map_err(error)?;
                tx.commit().map_err(error)?;
                Ok(removed > 0)
            })
            .await
    }

    /// Removes one worktree: the ownership lock is held for the association
    /// and Session-workspace checks and for registering `directory.root` as
    /// being deleted, then released for `remove` and reacquired to delete the
    /// record. A late association or Session creation fails the checks or
    /// meets the registered path instead of slipping in, and an unrelated
    /// operation proceeds while `remove` runs. The directory must have no
    /// association and no stored Session workspace at or under it; `remove`
    /// performs the Git removal and succeeds for a root already verified
    /// missing. Returns whether the record was removed.
    pub async fn remove_worktree(
        &self,
        directory: WorktreeDirectory,
        remove: impl FnOnce(PathBuf) -> BoxFuture<'static, Result<()>> + Send + 'static,
    ) -> Result<bool> {
        match self.remove_worktree_with(directory, remove).await {
            Ok(removed) => Ok(removed),
            Err(RemovalError::Store(error)) => Err(error),
            Err(RemovalError::Step(error)) => Err(error),
        }
    }

    /// The same removal with the caller's deletion step keeping its own error
    /// category. ManagedWorktrees uses this to answer `worktree_git_failed` and
    /// `worktree_interrupted` instead of folding them into the store error.
    pub(crate) async fn remove_worktree_with<E, F>(
        &self,
        directory: WorktreeDirectory,
        remove: F,
    ) -> std::result::Result<bool, RemovalError<E>>
    where
        E: Send + 'static,
        F: FnOnce(PathBuf) -> BoxFuture<'static, std::result::Result<(), E>> + Send + 'static,
    {
        let repository =
            stored_worktree_path(&directory.repository).map_err(RemovalError::Store)?;
        let root = stored_worktree_path(&directory.root).map_err(RemovalError::Store)?;
        let repository = repository.to_owned();
        let root = root.to_owned();
        let path = PathBuf::from(&root);
        let store = self.clone();
        tokio::spawn(async move {
            let deleting = {
                let _ownership = store.ownership.lock().await;
                if !store
                    .worktree_usages(directory)
                    .await
                    .map_err(RemovalError::Store)?
                    .is_empty()
                {
                    return Err(RemovalError::Store(AgentError::InUse(
                        "the worktree directory still has Session associations".into(),
                    )));
                }
                let sessions = store
                    .sessions_under_workspace(&path)
                    .await
                    .map_err(RemovalError::Store)?;
                if let Some(session) = sessions.first() {
                    return Err(RemovalError::Store(AgentError::InUse(format!(
                        "Session {session} uses this worktree"
                    ))));
                }
                store
                    .begin_deletion(&path)
                    .await
                    .map_err(RemovalError::Store)?
            };
            remove(path).await.map_err(RemovalError::Step)?;
            let _ownership = store.ownership.lock().await;
            let removed = store
                .forget_worktree(repository, root)
                .await
                .map_err(RemovalError::Store)?;
            drop(deleting);
            Ok(removed)
        })
        .await
        .map_err(|error| {
            RemovalError::Store(AgentError::Storage(format!(
                "the removal task failed: {error}"
            )))
        })?
    }

    /// Removes an unregistered directory: the ownership lock is held for the
    /// final record and workspace checks and for registering `path` as being
    /// deleted, then released for `remove`. A Session created or a directory
    /// recorded after the check fails the checks or meets the registered path,
    /// and a creation after the removal re-checks its missing workspace. The
    /// work runs in its own task, so dropping the caller neither releases the
    /// registration nor stops the deletion. The path is a store path, absolute
    /// without relative components, and neither a recorded worktree directory
    /// nor a stored Session workspace may be at or under it; `remove` re-checks
    /// the unregistered facts and performs the deletion. Returns whether the
    /// directory was still present when the lock was acquired; `false` means
    /// another removal already finished.
    pub async fn remove_unregistered_directory(
        &self,
        path: PathBuf,
        remove: impl FnOnce(PathBuf) -> BoxFuture<'static, Result<()>> + Send + 'static,
    ) -> Result<bool> {
        stored_worktree_path(&path)?;
        let store = self.clone();
        tokio::spawn(async move {
            let deleting = {
                let _ownership = store.ownership.lock().await;
                match tokio::fs::symlink_metadata(&path).await {
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
                    Err(_) => {}
                }
                let directories = store.worktree_directories().await?;
                if let Some(record) = directories
                    .iter()
                    .find(|record| record.directory.root.starts_with(&path))
                {
                    return Err(AgentError::InUse(format!(
                        "{} is a recorded worktree directory; remove it by task id",
                        record.directory.root.display()
                    )));
                }
                let sessions = store.sessions_under_workspace(&path).await?;
                if let Some(session) = sessions.first() {
                    return Err(AgentError::InUse(format!(
                        "Session {session} uses {}",
                        path.display()
                    )));
                }
                store.begin_deletion(&path).await?
            };
            remove(path).await?;
            drop(deleting);
            Ok(true)
        })
        .await
        .map_err(|error| AgentError::Storage(format!("the removal task failed: {error}")))?
    }

    /// Registers `path` as being deleted until the returned guard drops. The
    /// caller holds the ownership lock, so the checks that precede it and this
    /// registration are one step for every operation that looks at the same
    /// lock. A path that is itself, above or below a path already being
    /// removed is refused, which also refuses a second removal of the same
    /// worktree.
    async fn begin_deletion(&self, path: &Path) -> Result<Deleting> {
        let path = normalized(path).await;
        let mut deleting = self
            .deleting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(other) = deleting.iter().find(|other| overlaps(other, &path)) {
            return Err(AgentError::InUse(format!(
                "{} is being removed",
                other.display()
            )));
        }
        deleting.insert(path.clone());
        Ok(Deleting {
            store: self.clone(),
            path,
        })
    }

    /// Refuses a workspace or root that a removal is deleting now. The caller
    /// holds the ownership lock, which is the same lock a removal registers
    /// under, so a path seen as free cannot be registered before this
    /// operation records what it does with it. Call it before the caller's own
    /// existence check: the end of a deletion clears the registration, and a
    /// workspace that deletion removed then fails that check instead.
    async fn reject_deletion(&self, path: &Path) -> Result<()> {
        let path = normalized(path).await;
        let deleting = self
            .deleting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match deleting.iter().find(|other| overlaps(other, &path)) {
            Some(other) => Err(AgentError::InUse(format!(
                "{} is being removed",
                other.display()
            ))),
            None => Ok(()),
        }
    }

    /// Lists the Session associations of a recorded directory. An unknown
    /// directory or a candidate without remaining associations has no usages.
    pub async fn worktree_usages(
        &self,
        directory: WorktreeDirectory,
    ) -> Result<Vec<WorktreeUsage>> {
        let repository = stored_worktree_path(&directory.repository)?.to_owned();
        let root = stored_worktree_path(&directory.root)?.to_owned();
        let sqlite = match &self.backend {
            SessionBackend::Postgres(t) => return t.db.worktree_usages(&repository, &root).await,
            SessionBackend::Sqlite(t) => &t.db,
        };
        sqlite
            .run_read(move |connection| {
                connection
                    .prepare(
                        "SELECT session_id, subtree FROM session_worktrees \
                         WHERE repository=?1 AND root=?2 ORDER BY session_id",
                    )
                    .map_err(error)?
                    .query_map(params![repository, root], |row| {
                        Ok(WorktreeUsage {
                            session_id: row.get(0)?,
                            subtree: PathBuf::from(row.get::<_, String>(1)?),
                        })
                    })
                    .map_err(error)?
                    .collect::<rusqlite::Result<_>>()
                    .map_err(error)
            })
            .await
    }

    /// The managed-worktree creation each of the given Sessions recorded: its
    /// directory and the canonical source workspace it started from. Only a
    /// managed creation records a source, so a Session without one has no
    /// origin. The read walks the partial index over recorded sources.
    /// `cancelled` is called once when the read starts; when what it returns
    /// settles, or fails, the SQL is interrupted and `Cancelled` returns once
    /// the SQL has ended. A caller that never stops the read returns something
    /// that never settles. A dropped call stops the read too.
    pub async fn worktree_origins(
        &self,
        sessions: &[String],
        cancelled: dim_agent_capabilities::host::CancelledFn,
    ) -> Result<Vec<WorktreeOrigin>> {
        if sessions.is_empty() {
            return Ok(Vec::new());
        }
        let token = tokio_util::sync::CancellationToken::new();
        let _cancel_on_drop = token.clone().drop_guard();
        let cancel = &token;
        dim_agent_capabilities::host::call_until_cancelled(cancelled, token.clone(), async move {
            let sqlite = match &self.backend {
                SessionBackend::Postgres(t) => {
                    return t.db.worktree_origins(sessions, cancel).await;
                }
                SessionBackend::Sqlite(t) => &t.db,
            };
            let sessions = serde_json::to_string(sessions).map_err(error)?;
            let cancel = cancel.clone();
            sqlite
                .run_read_cancellable(cancel, move |connection| {
                    connection
                    .prepare(
                        "SELECT session_id, repository, root, source_cwd FROM session_worktrees \
                         WHERE session_id IN (SELECT value FROM json_each(?1)) \
                         AND source_cwd IS NOT NULL \
                         ORDER BY session_id, repository, root",
                    )
                    .map_err(error)?
                    .query_map(params![sessions], |row| {
                        Ok(WorktreeOrigin {
                            session_id: row.get(0)?,
                            repository: PathBuf::from(row.get::<_, String>(1)?),
                            root: PathBuf::from(row.get::<_, String>(2)?),
                            source: PathBuf::from(row.get::<_, String>(3)?),
                        })
                    })
                    .map_err(error)?
                    .collect::<rusqlite::Result<_>>()
                    .map_err(error)
                })
                .await
        })
        .await
    }
}

fn stored_worktree_path(path: &Path) -> Result<&str> {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, Component::CurDir | Component::ParentDir))
    {
        return Err(error(
            "a worktree path must be absolute without relative components",
        ));
    }
    path.to_str()
        .ok_or_else(|| error("a worktree path must be UTF-8"))
}

/// A path in the form every deletion check compares: the resolved directory, so
/// a route through a symlink and the directory it names overlap. A path that
/// cannot be resolved, such as one already deleted, keeps its own form.
async fn normalized(path: &Path) -> PathBuf {
    tokio::fs::canonicalize(path)
        .await
        .unwrap_or_else(|_| path.to_path_buf())
}

/// Whether one path is at or under the other.
fn overlaps(one: &Path, other: &Path) -> bool {
    one.starts_with(other) || other.starts_with(one)
}

/// The workspace a stored Session configuration names, read from the same text
/// `session_catalog` records it from. Text that does not carry one, or carries
/// an empty one, has no workspace to check.
fn config_cwd(config: &str) -> Option<PathBuf> {
    let cwd = serde_json::from_str::<serde_json::Value>(config)
        .ok()?
        .get("cwd")?
        .as_str()?
        .to_owned();
    if cwd.is_empty() {
        return None;
    }
    Some(PathBuf::from(cwd))
}

/// The Session directory, the `sessionFiles` service and the
/// `store` title operations. Session files live below the FileStorage root
/// `files_root`, which is the database directory.
pub struct SessionStorePlugin {
    pub(crate) postgres: Option<Arc<PostgresStorage>>,
    files_root: usize,
    db: Key<SqliteStorage>,
}
impl SessionStorePlugin {
    pub fn new(names: &Names<'_>, files_root: usize) -> rutis::Result<Self> {
        Ok(Self {
            postgres: None,
            files_root,
            db: names.key()?,
        })
    }
}
impl DynPlugin for SessionStorePlugin {
    fn name(&self) -> &str {
        "SessionStore"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.db.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let db = ctx.require_at(&self.db)?;
            let store = Arc::new(match &self.postgres {
                Some(pg) => {
                    pg.set_output_root(db.output_root.clone())?;
                    SessionStore::with_postgres(db, pg.clone(), ctx.clone(), self.files_root)
                }
                None => SessionStore::new(db, ctx.clone(), self.files_root),
            });
            let files = store.files.clone();
            let (backend, owned_files, titles) =
                (store.backend.clone(), files.clone(), store.titles.clone());
            ctx.effect(move || async move {
                titles.close().await;
                owned_files.close().await;
                match backend {
                    SessionBackend::Sqlite(timeline) => timeline.close().await,
                    SessionBackend::Postgres(timeline) => timeline.shutdown().await,
                }
                .map_err(Into::into)
            })?;
            files.start();
            ctx.provide_as::<SessionStore>(store.clone())?;
            let associations = store.clone();
            ctx.provide_as::<WorktreeAssociations>(Arc::new(WorktreeAssociations::new(Arc::new(
                move |request: WorktreeAssociation| {
                    let store = associations.clone();
                    Box::pin(async move {
                        store
                            .associate_worktree(
                                &request.session_id,
                                request.directory(),
                                PathBuf::from(&request.subtree),
                            )
                            .await
                            .map_err(|error| WorktreeAssociationError::Failed {
                                message: error.to_string(),
                            })
                    })
                },
            ))))?;
            let binding = Arc::new(SessionFiles(Arc::new(files)));
            ctx.provide_as::<SessionFiles>(binding)?;
            Ok(Effect::Done)
        })
    }
}

/// The stored Session ids equal to `candidate` under the case-insensitive
/// collation (#2204). The covering derived index `agent_sessions_session_id_nocase`
/// resolves the lookup; the caller compares bytes to tell a case-only variant,
/// which it rejects with InvalidInput, from a byte-identical duplicate, which
/// keeps its Storage error.
fn case_conflicts(connection: &Connection, candidate: &str) -> Result<Vec<String>> {
    let mut rows = Vec::new();
    let mut statement = connection
        .prepare_cached(
            "SELECT session_id FROM agent_sessions WHERE session_id = ?1 COLLATE NOCASE",
        )
        .map_err(error)?;
    for row in statement
        .query_map([candidate], |row| row.get::<_, String>(0))
        .map_err(error)?
    {
        rows.push(row.map_err(error)?);
    }
    Ok(rows)
}

/// The stored ids outside the alphabet every newly admitted id has, read
/// through the covering partial index `agent_sessions_session_id_non_ascii_word`
/// (#2204): they are the only ids that can share an output directory with a
/// newly admitted one beyond ASCII case folding. A store without legacy rows
/// is empty here, so the lookup is constant-time.
fn non_ascii_word_conflicts(connection: &Connection) -> Result<Vec<String>> {
    let mut rows = Vec::new();
    let mut statement = connection
        .prepare_cached(
            "SELECT session_id FROM agent_sessions WHERE session_id GLOB '*[^0-9A-Za-z_-]*'",
        )
        .map_err(error)?;
    for row in statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(error)?
    {
        rows.push(row.map_err(error)?);
    }
    Ok(rows)
}

/// The identity of `name` on a volume that folds case — APFS, HFS+ or a
/// Linux casefold directory — as one canonical key: the Unicode
/// default-ignorable code points stripped first, which a casefold volume
/// drops before comparing, then lowercase, uppercase, then ASCII-lowercase.
/// Lowercase alone misses the pairs whose lowercase is the same non-ASCII
/// letter while their uppercase differs; uppercasing in between maps every
/// folding pair onto one key — ASCII case, the Kelvin sign, the long s, ß/ẞ
/// onto ss, the ligatures onto their expansion.
fn casefold_name(name: &str) -> String {
    name.chars()
        .filter(|c| !is_default_ignorable(*c))
        .collect::<String>()
        .to_lowercase()
        .to_uppercase()
        .to_ascii_lowercase()
}

/// The Unicode default-ignorable code points a casefold volume strips from a
/// directory name before comparing it. Ranges per the
/// Default_Ignorable_Code_Point property in DerivedCoreProperties.txt
/// (Unicode 15.1): the soft hyphen, combining grapheme joiner, Arabic and
/// Mongolian format characters, the zero-width and directional formatting
/// characters, the Hangul fillers, variation selectors, tag characters and
/// the musical format controls.
fn is_default_ignorable(c: char) -> bool {
    matches!(c as u32,
        0x00AD | 0x034F | 0x061C | 0x115F..=0x1160 | 0x17B4..=0x17B5 | 0x180B..=0x180F
        | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x206F | 0x3164
        | 0xFE00..=0xFE0F | 0xFEFF | 0xFFA0 | 0xFFF0..=0xFFF8
        | 0x1BCA0..=0x1BCA3 | 0x1D173..=0x1D17A | 0xE0000..=0xE0FFF)
}

/// `stored` lowercased under the Windows volume rules: ASCII letters fold,
/// and the dotted capital İ, the dotless ı, the long s and the Kelvin sign
/// map onto their ASCII pair. Windows neither expands ß nor strips ignorable
/// characters; those forms are covered by the casefold rule.
fn windows_lower(stored: &str) -> String {
    stored
        .chars()
        .map(|c| match c {
            'A'..='Z' => c.to_ascii_lowercase(),
            '\u{130}' | '\u{131}' => 'i',
            '\u{17F}' => 's',
            '\u{212A}' => 'k',
            other => other,
        })
        .collect()
}

/// Whether two path components can address the same entry on a Windows
/// volume: equal after the syntactic rules — the part before the first
/// colon, which the directory itself and every stream of it share, trailing
/// dots and spaces trimmed — under the Windows case mapping, or one the 8.3
/// short name the volume can serve the other as.
fn windows_names_share(one: &str, other: &str) -> bool {
    let windows_name = |name: &str| {
        windows_lower(
            name.split(':')
                .next()
                .unwrap_or(name)
                .trim_end_matches(['.', ' ']),
        )
    };
    let (one, other) = (windows_name(one), windows_name(other));
    one == other || windows_8_3_share(&one, &other) || windows_8_3_share(&other, &one)
}

/// Whether `short` can be the 8.3 short name a Windows volume serves `long`
/// as, the directional half of [`windows_names_share`]: the classic form
/// truncates at the stem, so the name must exceed the eight characters the
/// volume caps the short form at.
fn windows_8_3_share(short: &str, long: &str) -> bool {
    long.len() > 8 && short.len() <= 8 && windows_8_3_collides(short, long)
}

/// Whether two path components can address the same entry under the identity
/// rules of a supported filesystem — a volume folding case, or a Windows
/// volume with its colon syntax, trailing characters and 8.3 short names.
fn components_share(one: &str, other: &str) -> bool {
    casefold_name(one) == casefold_name(other) || windows_names_share(one, other)
}

/// Whether `stem` (the Windows form of a stored id, tilde and tail included)
/// can be the 8.3 short name a Windows volume serves `candidate` as: the
/// classic form truncates the long name at the stem, and the hashed form
/// keeps the long name's leading characters, replaces the middle with four
/// hexadecimal checksum digits and appends the tail — so a candidate starting
/// with what precedes those digits collides with it too. The tails generated
/// are ASCII digits whose first digit runs from 1 upward, growing to two and
/// more digits as the collisions of one stem accumulate; the outer length
/// rule already caps the whole short name at eight characters.
fn windows_8_3_collides(stem: &str, candidate: &str) -> bool {
    let Some((stem, tail)) = stem.rsplit_once('~') else {
        return false;
    };
    if stem.is_empty()
        || !matches!(tail.bytes().next(), Some(b'1'..=b'9'))
        || !tail.bytes().all(|digit| digit.is_ascii_digit())
    {
        return false;
    }
    if candidate.starts_with(stem) {
        return true;
    }
    let letters: Vec<char> = stem.chars().collect();
    letters.len() >= 5
        && letters[letters.len() - 4..]
            .iter()
            .all(|c| c.is_ascii_hexdigit())
        && candidate.starts_with(&letters[..letters.len() - 4].iter().collect::<String>())
}

/// The volume a destination lives on, normalized so that the verbatim forms
/// a canonicalized Windows path carries name the same volume as the plain
/// forms (#2204): `\\?\C:` is `Disk('C')` and `\\?\UNC\host\share` is
/// `Unc(host, share)`. `Volume` is the host volume an output root or a rooted
/// path sits on when no letter or share names it — a POSIX store parsed under
/// Windows rules has no volume, yet every rooted id inherits it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum VolumeAnchor {
    Posix,
    Disk(char),
    Unc(String, String),
    Volume,
}

/// A resolved filesystem destination: the volume it lives on and the
/// components below that volume's anchor, `.` and `..` already consumed.
/// `undecidable` marks a shape no static resolution can place — a device
/// namespace path or a drive-relative one on its own volume — which refuses
/// every candidate rather than a directory it cannot name.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Destination {
    anchor: VolumeAnchor,
    segments: Vec<String>,
    undecidable: bool,
}

impl Destination {
    fn decided(anchor: VolumeAnchor, segments: Vec<String>) -> Self {
        Self {
            anchor,
            segments,
            undecidable: false,
        }
    }
    fn undecidable() -> Self {
        Self {
            anchor: VolumeAnchor::Volume,
            segments: Vec::new(),
            undecidable: true,
        }
    }
}

/// The output root as the filesystem sees it, parsed once per platform's
/// rules (#2204): POSIX separator parsing in `posix`, Windows prefix and
/// separator parsing in `windows`. Each side holds the literal absolute form
/// and, when it differs, the form the longest existing prefix canonicalizes
/// to — `/var` and `/private/var` are the same directory, and a comparison
/// that knew only one spelling would miss the overlap.
pub(super) struct OutputRoot {
    posix: Vec<Destination>,
    windows: Vec<Destination>,
}

/// The prefix a Windows parse strips before the segments: the volume the path
/// is anchored to, or the marker that the join keeps the base's anchor.
enum Prefix {
    Disk(char),
    Unc(String, String),
    /// Rooted at the volume of the path it is joined onto (`\abc`).
    Rooted,
    /// `\\?\` or `\\.\` without a drive letter or UNC share behind it:
    /// the device namespace, whose destinations no static comparison places.
    Device,
    /// `c:rest` with no separator after the colon: relative to the drive's
    /// own current directory, which a static check cannot know.
    DriveRelative(char),
    /// Two leading separators with no usable host and share.
    Malformed,
    /// No prefix: the join keeps the base.
    Join,
}

fn ascii_prefix_insensitive(text: &str, prefix: &str) -> bool {
    text.len() >= prefix.len()
        && text.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

/// `host\share\rest` with both parts nonempty: the normalized UNC anchor and
/// the rest. Host and share compare case-insensitively, so they normalize
/// lowercase here.
fn split_unc(text: &str) -> Option<(Prefix, &str)> {
    let mut parts = text.splitn(3, ['/', '\\']);
    let host = parts.next()?;
    let share = parts.next()?;
    if host.is_empty() || share.is_empty() {
        return None;
    }
    let rest = parts.next().unwrap_or("");
    Some((Prefix::Unc(host.to_lowercase(), share.to_lowercase()), rest))
}

/// Parses the Windows prefix of `text` — verbatim drive and UNC forms,
/// ordinary drive and UNC forms, rooted and drive-relative — returning the
/// rest of the string with the prefix removed.
fn windows_prefix(text: &str) -> (Prefix, &str) {
    let separator = |byte: u8| byte == b'/' || byte == b'\\';
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && separator(bytes[0]) && separator(bytes[1]) {
        let rest = text[2..].trim_start_matches(['/', '\\']);
        if let Some(device) = rest.strip_prefix('?') {
            let device = device.trim_start_matches(['/', '\\']);
            if ascii_prefix_insensitive(device, "unc") {
                let after = device[3..].trim_start_matches(['/', '\\']);
                if let Some((anchor, tail)) = split_unc(after) {
                    return (anchor, tail);
                }
                return (Prefix::Device, "");
            }
            let device_bytes = device.as_bytes();
            if device_bytes.len() >= 2
                && device_bytes[1] == b':'
                && device_bytes[0].is_ascii_alphabetic()
            {
                let tail = device[2..].trim_start_matches(['/', '\\']);
                return (
                    Prefix::Disk((device_bytes[0] as char).to_ascii_uppercase()),
                    tail,
                );
            }
            return (Prefix::Device, "");
        }
        if rest.starts_with('.') {
            return (Prefix::Device, "");
        }
        if let Some((anchor, tail)) = split_unc(rest) {
            return (anchor, tail);
        }
        return (Prefix::Malformed, "");
    }
    if bytes.first().is_some_and(|byte| separator(*byte)) {
        return (Prefix::Rooted, text[1..].trim_start_matches(['/', '\\']));
    }
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        let letter = (bytes[0] as char).to_ascii_uppercase();
        if bytes.len() >= 3 && separator(bytes[2]) {
            return (
                Prefix::Disk(letter),
                text[3..].trim_start_matches(['/', '\\']),
            );
        }
        return (Prefix::DriveRelative(letter), &text[2..]);
    }
    (Prefix::Join, text)
}

/// Resolution states one id may fork into. A segment of nothing but dots and
/// spaces keeps both its Windows resolution and its literal reading, so the
/// states multiply with the segment count; a segment whose doubling would
/// pass this cap ends the resolution as undecidable — the literal branch the
/// cap would drop is the only one that can prove an overlap, and a comparison
/// that cannot place the destination refuses rather than guessing disjoint.
const RESOLUTION_STATES: usize = 16;

/// Advances one Windows resolution state over a segment: exact `.` and `..`
/// resolve on every platform, a segment of nothing but dots and spaces
/// normalizes to one of them once the trailing trim consumes the tail — the
/// parent when it begins with `..`, the current directory otherwise — and
/// forks into that resolution reading and the literal one, anything else is a
/// name — pushed raw, since the comparison normalizes trailing characters.
/// `None` when the fork would pass [`RESOLUTION_STATES`]: the bounded
/// comparison cannot establish the destination, so the caller treats the id
/// as undecidable and refuses (#2204).
fn advance_windows(states: Vec<Vec<String>>, segment: &str) -> Option<Vec<Vec<String>>> {
    let trimmed = segment.trim_end_matches(['.', ' ']);
    if trimmed.is_empty()
        && !matches!(segment, "" | "." | "..")
        && states.len() * 2 > RESOLUTION_STATES
    {
        return None;
    }
    let mut advanced = Vec::new();
    for state in states {
        if segment.is_empty() || segment == "." {
            advanced.push(state);
            continue;
        }
        if segment == ".." {
            let mut state = state;
            state.pop();
            advanced.push(state);
            continue;
        }
        if trimmed.is_empty() {
            let mut resolved = state.clone();
            if segment.starts_with("..") {
                resolved.pop();
            }
            advanced.push(resolved);
            let mut literal = state;
            literal.push(segment.into());
            advanced.push(literal);
            continue;
        }
        let mut state = state;
        state.push(segment.into());
        advanced.push(state);
    }
    Some(advanced)
}

/// Advances one POSIX resolution state over a segment: only exact `.` and
/// `..` resolve, every other byte sequence — trailing dots and spaces
/// included — is a literal name.
fn advance_posix(state: &mut Vec<String>, segment: &str) {
    if segment.is_empty() || segment == "." {
        return;
    }
    if segment == ".." {
        state.pop();
        return;
    }
    state.push(segment.into());
}

/// The destinations `stored` resolves to under a POSIX parse: `/` separates,
/// a leading one anchors the path at the POSIX root and replaces the output
/// root, anything else joins below it.
fn posix_destination(root: &Destination, stored: &str) -> Destination {
    let (mut segments, anchor) = if stored.starts_with('/') {
        (Vec::new(), VolumeAnchor::Posix)
    } else {
        (root.segments.clone(), root.anchor.clone())
    };
    for segment in stored.split('/') {
        advance_posix(&mut segments, segment);
    }
    Destination::decided(anchor, segments)
}

/// The destinations `stored` resolves to under a Windows parse — both
/// separators, the prefix handling of [`windows_prefix`], relative segments
/// resolved — one per fork the ambiguous segments take, and `None` for the
/// drive-relative shape provably disjoint from the root's volume. A rooted
/// id inherits the root form's anchor: joining `\abc` onto `C:\x` yields
/// `C:\abc`.
fn windows_destinations(root: &Destination, stored: &str) -> Vec<Destination> {
    let (prefix, text) = windows_prefix(stored);
    if let Prefix::DriveRelative(letter) = prefix {
        // A drive-relative id resolves against the drive's own current
        // directory, which no static comparison knows: undecidable where the
        // root can be that drive, disjoint where it provably is not.
        if root.anchor == VolumeAnchor::Disk(letter) || root.anchor == VolumeAnchor::Volume {
            return vec![Destination::undecidable()];
        }
        return Vec::new();
    }
    if matches!(prefix, Prefix::Device | Prefix::Malformed) {
        return vec![Destination::undecidable()];
    }
    let anchor = match &prefix {
        Prefix::Join | Prefix::Rooted => root.anchor.clone(),
        Prefix::Disk(letter) => VolumeAnchor::Disk(*letter),
        Prefix::Unc(host, share) => VolumeAnchor::Unc(host.clone(), share.clone()),
        Prefix::DriveRelative(_) | Prefix::Device | Prefix::Malformed => {
            unreachable!()
        }
    };
    // A provably disjoint volume answers the comparison before any segment
    // resolution runs, so a state-cap undecidable cannot widen a disjoint
    // drive into a refusal (#2204).
    if anchors_disjoint(&anchor, &root.anchor) {
        return Vec::new();
    }
    let mut states = if matches!(prefix, Prefix::Join) {
        vec![root.segments.clone()]
    } else {
        vec![Vec::new()]
    };
    for segment in text.split(['/', '\\']) {
        let Some(advanced) = advance_windows(states, segment) else {
            return vec![Destination::undecidable()];
        };
        states = advanced;
    }
    states
        .into_iter()
        .map(|segments| Destination::decided(anchor.clone(), segments))
        .collect()
}

/// The Windows parse of an absolute root path: the prefix names its anchor,
/// the segments below resolve lexically. Rooted and unanchored forms — a
/// POSIX path read under Windows rules — sit on the host volume.
fn windows_root(text: &str) -> Destination {
    let (prefix, rest) = windows_prefix(text);
    let mut segments: Vec<String> = Vec::new();
    for segment in rest.split(['/', '\\']) {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            segments.pop();
            continue;
        }
        segments.push(segment.into());
    }
    let anchor = match prefix {
        Prefix::Disk(letter) => VolumeAnchor::Disk(letter),
        Prefix::Unc(host, share) => VolumeAnchor::Unc(host, share),
        _ => VolumeAnchor::Volume,
    };
    Destination::decided(anchor, segments)
}

/// The POSIX parse of an absolute root path.
fn posix_root(text: &str) -> Destination {
    let mut segments: Vec<String> = Vec::new();
    for segment in text.split('/') {
        advance_posix(&mut segments, segment);
    }
    Destination::decided(VolumeAnchor::Posix, segments)
}

/// The real forms of `output_root`: the absolute literal spelling and the
/// spelling the longest existing prefix canonicalizes to with the missing
/// tail rejoined — the same directory either way once the filesystem
/// resolves it. Canonicalization failure of the whole chain keeps the
/// literal form, which is correct for the fresh paths a new home carries.
fn real_root_forms(output_root: &Path) -> Vec<PathBuf> {
    let absolute = std::env::current_dir()
        .map(|cwd| cwd.join(output_root))
        .unwrap_or_else(|_| output_root.to_path_buf());
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    let mut existing = absolute.as_path();
    loop {
        match existing.canonicalize() {
            Ok(canonical) => {
                let mut form = canonical;
                for component in missing.iter().rev() {
                    form.push(component);
                }
                let mut forms = vec![absolute];
                if form != forms[0] {
                    forms.push(form);
                }
                return forms;
            }
            Err(_) => {
                let Some(parent) = existing.parent() else {
                    return vec![absolute];
                };
                match existing.file_name() {
                    Some(name) => missing.push(name.to_os_string()),
                    None => return vec![absolute],
                }
                existing = parent;
            }
        }
    }
}

/// The output root's destinations per platform parse. Components are strings
/// because resolution and comparison are textual; a non-UTF-8 component
/// compares by its lossy form, which can only widen a refusal. Resolving the
/// root probes the filesystem, so the admission only runs it outside every
/// write lock, once the legacy index proves a comparison is needed (#2204).
pub(super) fn output_root_destinations(output_root: &Path) -> OutputRoot {
    #[cfg(feature = "testing")]
    testing::resolution(output_root);
    let mut posix = Vec::new();
    let mut windows = Vec::new();
    for form in real_root_forms(output_root) {
        let text = form.to_string_lossy().into_owned();
        for destination in [posix_root(&text), windows_root(&text)] {
            let targets = if destination.anchor == VolumeAnchor::Posix {
                &mut posix
            } else {
                &mut windows
            };
            if !targets.contains(&destination) {
                targets.push(destination);
            }
        }
    }
    OutputRoot { posix, windows }
}

/// Whether two anchors provably never name the same volume: the POSIX root
/// against anything the Windows parse produces, two drive letters, or two
/// UNC shares. Everything else stays undecided — `Volume` can be any letter,
/// and a UNC share can alias a drive — so the segments decide, and where the
/// segments cannot (a UNC path against a non-UNC root) the branch refuses.
fn anchors_disjoint(one: &VolumeAnchor, other: &VolumeAnchor) -> bool {
    match (one, other) {
        (VolumeAnchor::Posix, anchor) | (anchor, VolumeAnchor::Posix) => {
            *anchor != VolumeAnchor::Posix
        }
        (VolumeAnchor::Disk(a), VolumeAnchor::Disk(b)) => a != b,
        (VolumeAnchor::Unc(host_a, share_a), VolumeAnchor::Unc(host_b, share_b)) => {
            host_a != host_b || share_a != share_b
        }
        _ => false,
    }
}

/// Whether one resolved branch overlaps the candidate's output directory:
/// the candidate's directory is the root form with the candidate appended,
/// so a positional walk over the shorter side decides — equality or one side
/// a prefix of the other is an overlap, any divergence within the walk is
/// disjoint. Segments compare under the union of the identity rules a
/// supported filesystem applies. A mixed UNC/non-UNC pair can never prove
/// its segments align on one volume — the share can alias the drive — so it
/// refuses without the walk.
fn branch_overlaps_candidate(branch: &Destination, root: &Destination, candidate: &str) -> bool {
    if branch.undecidable {
        return true;
    }
    if anchors_disjoint(&branch.anchor, &root.anchor) {
        return false;
    }
    let unc = |anchor: &VolumeAnchor| matches!(anchor, VolumeAnchor::Unc(_, _));
    if unc(&branch.anchor) != unc(&root.anchor) {
        return true;
    }
    let length = branch.segments.len().min(root.segments.len() + 1);
    for position in 0..length {
        let root_component = if position < root.segments.len() {
            root.segments[position].as_str()
        } else {
            candidate
        };
        if !components_share(&branch.segments[position], root_component) {
            return false;
        }
    }
    true
}

/// Whether a stored Session id can share its output directory with a newly
/// admitted id, judged on the resolved destinations (#2204): the id parses
/// under both platforms' rules, each parse against the root forms of its own
/// platform, and any branch whose destination equals or contains the
/// candidate's directory — or whose destination no static resolution can
/// place — refuses. An id resolving onto the output root or one of its
/// ancestors overlaps every candidate, so it refuses them all until its row
/// is deleted; that is the isolation the refusal protects, not a false
/// positive. Both rule sets apply wherever the store runs, so a store moving
/// between platforms keeps its isolation: refusing too much is safe, missing
/// a collision is not.
pub(super) fn shares_output_directory(root: &OutputRoot, stored: &str, candidate: &str) -> bool {
    for form in &root.posix {
        let branch = posix_destination(form, stored);
        if branch_overlaps_candidate(&branch, form, candidate) {
            return true;
        }
    }
    for form in &root.windows {
        for branch in windows_destinations(form, stored) {
            if branch_overlaps_candidate(&branch, form, candidate) {
                return true;
            }
        }
    }
    false
}

/// Inserts a Session record after the admission check. Returns `true` when
/// `output_root` was `None` and the legacy index is not empty: nothing was
/// inserted, and the caller must resolve the output root outside the write
/// lock and run the insertion again with `Some` (#2204).
fn create_session(
    connection: &Connection,
    output_root: Option<&OutputRoot>,
    session: &str,
    config: &SessionConfig,
    leader: Option<&str>,
    origin: SessionOrigin,
) -> Result<bool> {
    dim_agent_runtime::check_new_session_id(session)?;
    if reject_conflicting_id(connection, output_root, session)? {
        return Ok(true);
    }
    let config = serde_json::to_string(config).map_err(error)?;
    connection
        .execute(
            "INSERT INTO agent_sessions (session_id, config, created_at_ms, leader_session_id, origin) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                session,
                config,
                sql_sequence(dim_agent_runtime::core::unix_millis())?,
                leader,
                origin.as_str()
            ],
        )
        .map_err(error)?;
    let info = BranchRecord {
        id: ROOT_BRANCH_ID.into(),
        parent: None,
        branch_point: None,
        create_anchor: None,
        title: None,
    };
    insert_branch(connection, session, &info)?;
    super::catalog::create(connection, session)?;
    Ok(false)
}
/// The creation origin a stored value names. The column's `CHECK` and the
/// format gate keep any other text out; reaching this error means the store
/// was written around them, so it is reported rather than mapped to a value.
pub(super) fn origin_from_stored(text: &str) -> Result<SessionOrigin> {
    SessionOrigin::from_stored(text)
        .ok_or_else(|| error(format!("Session origin {text:?} is not a stored origin")))
}
pub(super) fn stored_origin(row: &rusqlite::Row<'_>, index: usize) -> Result<SessionOrigin> {
    origin_from_stored(&row.get::<_, String>(index).map_err(error)?)
}
fn insert_branch(connection: &Connection, session: &str, info: &BranchRecord) -> Result<()> {
    connection
        .prepare_cached("INSERT INTO timeline_branches VALUES (?1, ?2, ?3, 0)")
        .map_err(error)?
        .execute(params![
            session,
            info.id,
            serde_json::to_string(info).map_err(error)?
        ])
        .map_err(error)?;
    super::members::branch(connection, session, &info.id)?;
    Ok(())
}
fn writer_operation<T>(operation: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(operation)).unwrap_or_else(|panic| {
        Err(error(format!(
            "Timeline writer operation panicked: {}",
            panic_message(panic)
        )))
    })
}
/// Writes each Session's prepared content rows, then its batches.
fn transaction<'a>(
    connection: &mut Connection,
    path: &std::path::Path,
    mut sessions: impl Iterator<Item = (&'a [&'a TimelineBatch], &'a Prepared, &'a str)>,
) -> Result<()> {
    writer_operation(|| {
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|failure| {
                tracing::error!(db_path = %path.display(), adapter = "rust", phase = "BEGIN", pid = std::process::id(), sqlite_code = ?failure.sqlite_error_code(), %failure, "storage.transaction");
                error(failure)
            })?;
        let written = sessions.try_for_each(|(batches, prepared, default)| {
            let mut insert = tx
                .prepare_cached("INSERT OR IGNORE INTO timeline_content VALUES (?1, ?2, ?3, ?4)")
                .map_err(error)?;
            let session = &batches[0].key.session_id;
            for row in &prepared.content {
                insert
                    .execute(params![session, row.hash, row.kind, row.body])
                    .map_err(error)?;
            }
            let mut outputs = BTreeMap::new();
            let mut tails = super::text::TextTails::default();
            batches
                .iter()
                .zip(&prepared.lists)
                .try_for_each(|(batch, lists)| {
                    write_batch(&tx, batch, lists, default, &mut outputs, &mut tails)
                })?;
            for (branch, output) in &mut outputs {
                flush_output(&tx, session, branch, output)?;
            }
            tails.flush(&tx, session)
        });
        match written {
        Ok(()) => tx.commit().map_err(|failure| {
            tracing::error!(db_path = %path.display(), adapter = "rust", phase = "COMMIT", pid = std::process::id(), sqlite_code = ?failure.sqlite_error_code(), %failure, "storage.transaction");
            error(failure)
        }),
        Err(failure) => {
            tracing::error!(db_path = %path.display(), adapter = "rust", phase = "callback", pid = std::process::id(), %failure, "storage.transaction");
            if let Err(rollback) = tx.rollback() {
                tracing::error!(db_path = %path.display(), adapter = "rust", phase = "ROLLBACK", pid = std::process::id(), sqlite_code = ?rollback.sqlite_error_code(), %rollback, "storage.transaction");
                return Err(failure.with_cleanup(error(rollback)));
            }
            Err(failure)
        }
    }
    })
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "encoding", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum Row {
    Event {
        record: Box<WireEvent>,
    },
    Output {
        turn_id: String,
        request_id: String,
        started_at: u64,
        records: Vec<WireEvent>,
    },
}
impl Row {
    pub(super) fn wires_mut(&mut self) -> &mut [WireEvent] {
        match self {
            Row::Event { record } => std::slice::from_mut(record),
            Row::Output { records, .. } => records,
        }
    }
    pub(super) fn wires(&self) -> &[WireEvent] {
        match self {
            Row::Event { record } => std::slice::from_ref(record),
            Row::Output { records, .. } => records,
        }
    }
}
/// Whether a row of `kind` is written as an output row: several deltas of one
/// request share one stored row, so their text candidates carry the tail of the
/// deltas before them rather than only their own body.
pub(super) fn output_row(kind: &str) -> bool {
    matches!(kind, "step/text" | "step/thinking")
}
fn head(connection: &Connection, key: &TimelineKey) -> Result<u64> {
    connection
        .prepare_cached(
            "SELECT sequence FROM timeline_branches WHERE session_id = ?1 AND branch_id = ?2",
        )
        .map_err(error)?
        .query_row(params![key.session_id, key.branch_id], |row| {
            read_sequence(row, 0)
        })
        .map_err(error)
}
pub(super) fn read_sequence(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<u64> {
    let value: i64 = row.get(index)?;
    u64::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(index, value))
}
fn sql_sequence(value: u64) -> Result<i64> {
    i64::try_from(value).map_err(error)
}
fn sequence_value(value: i64) -> Result<u64> {
    u64::try_from(value).map_err(|_| error("invalid Timeline sequence"))
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum OutputDirty {
    Clean,
    Insert,
    Update,
}

struct OutputRow {
    sequence: u64,
    last_sequence: u64,
    kind: String,
    flags: (bool, bool),
    bytes: usize,
    dirty: OutputDirty,
    row: Row,
}

fn json_len<T: Serialize>(value: &T) -> Result<usize> {
    struct Counter(usize);
    impl std::io::Write for Counter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter(0);
    serde_json::to_writer(&mut counter, value).map_err(error)?;
    Ok(counter.0)
}

fn flush_output(
    connection: &Connection,
    session: &str,
    branch: &str,
    output: &mut OutputRow,
) -> Result<()> {
    match output.dirty {
        OutputDirty::Clean => return Ok(()),
        OutputDirty::Insert => {
            let body = serde_json::to_string(&output.row).map_err(error)?;
            debug_assert_eq!(body.len(), output.bytes);
            connection
                .prepare_cached(
                    "INSERT INTO timeline_events VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, ?8)",
                )
                .map_err(error)?
                .execute(params![
                    session,
                    branch,
                    sql_sequence(output.sequence)?,
                    sql_sequence(output.last_sequence)?,
                    output.kind,
                    body,
                    i64::from(output.flags.0),
                    i64::from(output.flags.1),
                ])
                .map_err(error)?;
        }
        OutputDirty::Update => {
            let body = serde_json::to_string(&output.row).map_err(error)?;
            debug_assert_eq!(body.len(), output.bytes);
            connection
                .prepare_cached(
                    "UPDATE timeline_events SET last_sequence = ?3, body = ?4 WHERE session_id = ?1 AND branch_id = ?2 AND sequence = ?5",
                )
                .map_err(error)?
                .execute(params![
                    session,
                    branch,
                    sql_sequence(output.last_sequence)?,
                    body,
                    sql_sequence(output.sequence)?,
                ])
                .map_err(error)?;
        }
    }
    output.dirty = OutputDirty::Clean;
    Ok(())
}

/// Writes `batch`, with `lists` the prepared lists of each of its records.
fn write_batch(
    connection: &Connection,
    batch: &TimelineBatch,
    lists: &[Vec<Option<ListReferences>>],
    default: &str,
    outputs: &mut BTreeMap<String, OutputRow>,
    tails: &mut super::text::TextTails,
) -> Result<()> {
    #[cfg(test)]
    if let Some(fault) = batch.fault {
        fault("write");
    }
    let mut sequence = head(connection, &batch.key)?;
    for (record, lists) in batch.events.iter().zip(lists) {
        if record.event.sequence != sequence + 1 {
            return Err(error("Timeline sequence is not contiguous"));
        }
        sequence += 1;
        let mut wire = codec::encode(record, lists.iter().cloned())?;
        let kind = record.event.kind.key();
        if !output_row(kind) {
            super::text::write_event(
                connection,
                &batch.key.session_id,
                &batch.key.branch_id,
                sequence,
                &wire.event,
                tails,
            )?;
        }
        wire.externalize_arrays(connection, &batch.key.session_id)?;
        match &record.event.kind {
            EventKind::Text(data) | EventKind::Thinking(data) => {
                if !outputs.contains_key(&batch.key.branch_id) {
                    let previous: Option<(u64, u64, String, String, i64, i64)> = connection
                        .prepare_cached("SELECT sequence, last_sequence, kind, body, context_render, context_state FROM timeline_events WHERE session_id = ?1 AND branch_id = ?2 ORDER BY sequence DESC LIMIT 1")
                        .map_err(error)?
                        .query_row(params![batch.key.session_id, batch.key.branch_id], |row| {
                            Ok((
                                read_sequence(row, 0)?,
                                read_sequence(row, 1)?,
                                row.get(2)?,
                                row.get(3)?,
                                row.get(4)?,
                                row.get(5)?,
                            ))
                        })
                        .optional()
                        .map_err(error)?;
                    if let Some((sequence, last_sequence, previous_kind, body, render, state)) =
                        previous
                        && previous_kind == kind
                        && body.len() < 4096
                    {
                        let row: Row = serde_json::from_str(&body).map_err(error)?;
                        let bytes = json_len(&row)?;
                        outputs.insert(
                            batch.key.branch_id.clone(),
                            OutputRow {
                                sequence,
                                last_sequence,
                                kind: previous_kind,
                                flags: (render != 0, state != 0),
                                bytes,
                                dirty: OutputDirty::Clean,
                                row,
                            },
                        );
                    }
                }
                let merge_sequence = outputs.get(&batch.key.branch_id).and_then(|previous| {
                    let Row::Output {
                        turn_id,
                        request_id,
                        started_at,
                        ..
                    } = &previous.row
                    else {
                        return None;
                    };
                    (previous.kind == kind
                        && previous.bytes < 4096
                        && *turn_id == data.turn_id
                        && *request_id == data.request_id
                        && record.event.create_at.saturating_sub(*started_at) < 1000)
                        .then_some(previous.sequence)
                });
                let physical = merge_sequence.unwrap_or(sequence);
                super::text::write_event(
                    connection,
                    &batch.key.session_id,
                    &batch.key.branch_id,
                    physical,
                    &wire.event,
                    tails,
                )?;
                let output_data = wire.event["data"]
                    .as_object_mut()
                    .ok_or_else(|| error("output data is missing in event encoding"))?;
                output_data.remove("turn_id");
                output_data.remove("request_id");
                super::identities::insert(
                    connection,
                    &batch.key.session_id,
                    &batch.key.branch_id,
                    physical,
                    &record.event.id,
                    sequence,
                )?;
                if merge_sequence.is_some() {
                    let previous = outputs
                        .get_mut(&batch.key.branch_id)
                        .expect("merge target exists");
                    let added = 1 + json_len(&wire)?;
                    let Row::Output { records, .. } = &mut previous.row else {
                        unreachable!("output cache holds output rows")
                    };
                    records.push(wire);
                    previous.last_sequence = sequence;
                    previous.bytes += added;
                    if previous.dirty == OutputDirty::Clean {
                        previous.dirty = OutputDirty::Update;
                    }
                    continue;
                }
                if let Some(mut previous) = outputs.remove(&batch.key.branch_id) {
                    flush_output(
                        connection,
                        &batch.key.session_id,
                        &batch.key.branch_id,
                        &mut previous,
                    )?;
                }
                let row = Row::Output {
                    turn_id: data.turn_id.clone(),
                    request_id: data.request_id.clone(),
                    started_at: record.event.create_at,
                    records: vec![wire],
                };
                let bytes = json_len(&row)?;
                outputs.insert(
                    batch.key.branch_id.clone(),
                    OutputRow {
                        sequence,
                        last_sequence: sequence,
                        kind: kind.into(),
                        flags: record.event.context_flags(),
                        bytes,
                        dirty: OutputDirty::Insert,
                        row,
                    },
                );
            }
            _ => {
                if let Some(mut previous) = outputs.remove(&batch.key.branch_id) {
                    flush_output(
                        connection,
                        &batch.key.session_id,
                        &batch.key.branch_id,
                        &mut previous,
                    )?;
                }
                insert_event(
                    connection,
                    &batch.key,
                    sequence,
                    kind,
                    record.event.context_flags(),
                    &Row::Event {
                        record: Box::new(wire),
                    },
                )?;
            }
        }
        super::members::event(
            connection,
            &batch.key.session_id,
            &batch.key.branch_id,
            &record.event,
        )?;
        if let EventKind::BranchCreate(data) = &record.event.kind {
            let info = BranchRecord {
                id: data.branch.clone(),
                parent: Some(batch.key.branch_id.clone()),
                branch_point: Some(match data.at {
                    BranchCreateAt::Sequence { sequence } => sequence,
                    BranchCreateAt::Create {} => sequence,
                }),
                create_anchor: Some(sequence),
                title: Some(dim_agent_types::branch_title(
                    data.title.as_deref(),
                    &data.prompt,
                )),
            };
            insert_branch(connection, &batch.key.session_id, &info)?;
        }
        if let EventKind::BranchDefault(data) = &record.event.kind {
            if let Some(output) = outputs.get_mut(&data.branch) {
                flush_output(connection, &batch.key.session_id, &data.branch, output)?;
            }
            // A move is not activity: the catalog takes the new line's own
            // latest activity in this transaction, so an idle move never
            // leaves the catalog recent by the line it left (design §14,
            // §15). One indexed read of that line; no scan of the history.
            super::catalog::refresh_activity(connection, &batch.key.session_id, &data.branch)?;
        }
    }
    connection
        .prepare_cached(
            "UPDATE timeline_branches SET sequence = ?3 WHERE session_id = ?1 AND branch_id = ?2",
        )
        .map_err(error)?
        .execute(params![
            batch.key.session_id,
            batch.key.branch_id,
            sql_sequence(sequence)?
        ])
        .map_err(error)?;
    if batch.key.branch_id == default {
        // The batch's own activity, newest first: a housekeeping batch does
        // not touch the stored activity time (issue #1099).
        if let Some(last) = batch
            .events
            .iter()
            .rev()
            .find(|record| super::catalog::activity(&record.event.kind))
        {
            connection
                .execute(
                    "UPDATE session_catalog SET updated_at_ms=?2 WHERE session_id=?1",
                    params![batch.key.session_id, sql_sequence(last.event.create_at)?],
                )
                .map_err(error)?;
        }
    }
    // The preview comes from the root, the line that holds the Session's first
    // words, whatever line the conversation moved to (session catalog §3.3).
    if batch.key.branch_id == ROOT_BRANCH_ID
        && batch.events.first().is_some_and(|record| record.event.sequence <= 256)
        && batch.events.iter().any(|record| {
            matches!(&record.event.kind, EventKind::InputMessage(input) if input.user.is_some())
        })
    {
        if let Some(output) = outputs.get_mut(ROOT_BRANCH_ID) {
            flush_output(connection, &batch.key.session_id, ROOT_BRANCH_ID, output)?;
        }
        super::catalog::refresh_preview(connection, &batch.key.session_id)?;
    }
    Ok(())
}
fn insert_event(
    connection: &Connection,
    key: &TimelineKey,
    sequence: u64,
    kind: &str,
    flags: (bool, bool),
    row: &Row,
) -> Result<usize> {
    let body = serde_json::to_string(row).map_err(error)?;
    connection
        .prepare_cached("INSERT INTO timeline_events VALUES (?1, ?2, ?3, ?3, ?4, ?5, ?6, ?7, ?8)")
        .map_err(error)?
        .execute(params![
            key.session_id,
            key.branch_id,
            sql_sequence(sequence)?,
            kind,
            body,
            match row {
                Row::Event { record } => record.event["id"].as_str(),
                Row::Output { .. } => None,
            },
            i64::from(flags.0),
            i64::from(flags.1),
        ])
        .map_err(error)?;
    Ok(body.len())
}
/// A stored row whose records are decoded in order, across connection holds.
struct Fetched {
    first: u64,
    last: u64,
    kind: String,
    /// Records not decoded yet.
    wires: VecDeque<WireEvent>,
    records: Vec<StoredEvent>,
}
impl Fetched {
    fn parse(first: u64, last: u64, kind: String, body: &str) -> Result<Self> {
        let row: Row = serde_json::from_str(body).map_err(error)?;
        let wires = match row {
            Row::Event { record } => VecDeque::from([*record]),
            Row::Output {
                turn_id,
                request_id,
                records,
                ..
            } => {
                if !output_row(&kind) {
                    return Err(error("output row has invalid event kind"));
                }
                records
                    .into_iter()
                    .map(|mut wire| {
                        let data = wire.event["data"]
                            .as_object_mut()
                            .ok_or_else(|| error("output data is missing"))?;
                        data.insert("turn_id".into(), turn_id.clone().into());
                        data.insert("request_id".into(), request_id.clone().into());
                        Ok(wire)
                    })
                    .collect::<Result<_>>()?
            }
        };
        Ok(Self {
            first,
            last,
            kind,
            wires,
            records: vec![],
        })
    }
}
/// The rows of one query, decoded in sequence order with one `Reader`.
struct Rows {
    fetched: VecDeque<Fetched>,
    decoded: Vec<Fetched>,
}
impl Rows {
    /// The rows of `key` that hold a sequence of `range`.
    fn fetch(
        connection: &Connection,
        key: &TimelineKey,
        range: &RangeInclusive<u64>,
    ) -> Result<Self> {
        let mut query = connection.prepare_cached("SELECT sequence, last_sequence, kind, body FROM timeline_events WHERE session_id = ?1 AND branch_id = ?2 AND sequence >= coalesce((SELECT max(sequence) FROM timeline_events WHERE session_id = ?1 AND branch_id = ?2 AND sequence <= ?3), ?3) AND sequence <= ?4 AND last_sequence >= ?3 ORDER BY sequence").map_err(error)?;
        let rows = query
            .query_map(
                params![
                    key.session_id,
                    key.branch_id,
                    sql_sequence(*range.start())?,
                    sql_sequence(*range.end())?
                ],
                |row| {
                    Ok((
                        read_sequence(row, 0)?,
                        read_sequence(row, 1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                },
            )
            .map_err(error)?;
        let fetched = rows
            .map(|row| {
                let (first, last, kind, body) = row.map_err(error)?;
                Fetched::parse(first, last, kind, &body)
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            fetched,
            decoded: vec![],
        })
    }
    /// Decodes rows in order: `true` once every row is decoded, `false`
    /// when this hold ran out of node loads.
    fn advance(
        &mut self,
        connection: &Connection,
        session: &str,
        reader: &mut Reader,
    ) -> Result<bool> {
        while let Some(row) = self.fetched.front_mut() {
            while let Some(wire) = row.wires.pop_front() {
                match reader.decode(connection, session, wire)? {
                    Ok(record) => row.records.push(record),
                    Err(wire) => {
                        row.wires.push_front(wire);
                        return Ok(false);
                    }
                }
            }
            let row = self.fetched.pop_front().expect("row is being decoded");
            if row.records.is_empty()
                || row
                    .records
                    .iter()
                    .any(|record| record.event.kind.key() != row.kind)
            {
                return Err(error("stored event kind does not match row"));
            }
            self.decoded.push(row);
        }
        Ok(true)
    }
    /// The decoded records within `range`, after the row checks of a range
    /// read; `boundary` also requires `range` to end on a batch boundary
    /// and, after the first sequence, to have no gap.
    fn records(&mut self, range: &RangeInclusive<u64>, boundary: bool) -> Result<Vec<StoredEvent>> {
        let mut records = vec![];
        for row in std::mem::take(&mut self.decoded) {
            if row.records.first().unwrap().event.sequence != row.first
                || row.records.last().unwrap().event.sequence != row.last
                || row
                    .records
                    .windows(2)
                    .any(|pair| pair[0].event.sequence + 1 != pair[1].event.sequence)
            {
                return Err(error("stored output sequence range is invalid"));
            }
            records.extend(
                row.records
                    .into_iter()
                    .filter(|record| range.contains(&record.event.sequence)),
            );
        }
        if boundary
            && records
                .last()
                .is_some_and(|record| record.batch_end > *range.end())
        {
            return Err(AgentError::InvalidInput(format!(
                "sequence {} is inside an atomic batch",
                range.end()
            )));
        }
        if boundary && *range.start() > 0 && records.len() as u64 != range.end() - range.start() + 1
        {
            return Err(error("Timeline read contains a sequence gap"));
        }
        Ok(records)
    }
}
/// Runs `step` with `reader` in read-connection holds until it returns `true`;
/// each hold is one `run_read` and allows `reader` at most
/// `NODE_LOADS_PER_HOLD` node loads (§7.2 of the request storage design), so a
/// waiting writer gets its own connection between them. `state` carries the
/// work across holds.
async fn holds<S: Send + 'static>(
    db: &Arc<SqliteStorage>,
    reader: &mut Reader,
    state: S,
    step: impl Fn(&Connection, &mut Reader, &mut S) -> Result<bool> + Send + Sync + 'static,
) -> Result<S> {
    let step = Arc::new(step);
    let mut state = state;
    loop {
        let (step, mut owned) = (step.clone(), std::mem::take(reader));
        let (result, owned, returned) = db
            .run_read(move |connection| {
                owned.begin_hold();
                let result = step(connection, &mut owned, &mut state);
                Ok((result, owned, state))
            })
            .await?;
        *reader = owned;
        state = returned;
        if result? {
            return Ok(state);
        }
    }
}
/// The records of `key` in `range`, decoded with `reader`.
pub(super) async fn read_range(
    db: &Arc<SqliteStorage>,
    reader: &mut Reader,
    key: &TimelineKey,
    range: RangeInclusive<u64>,
    boundary: bool,
) -> Result<Vec<StoredEvent>> {
    if range.is_empty() {
        return Ok(vec![]);
    }
    let (key, fetch) = (key.clone(), range.clone());
    let rows = holds(
        db,
        reader,
        None,
        move |connection, reader, rows: &mut Option<Rows>| {
            let rows = match rows {
                Some(rows) => rows,
                None => rows.insert(Rows::fetch(connection, &key, &fetch)?),
            };
            rows.advance(connection, &key.session_id, reader)
        },
    )
    .await?;
    rows.expect("a finished read fetched its rows")
        .records(&range, boundary)
}

impl SqliteTimelineStore {
    /// The prepare step of `session.fork`
    /// ([S5c §6.3](../../../../docs/design/appserver/session-deletion-and-fork.md#63-what-a-fork-copies)):
    /// `fork` gets the source's `SessionConfig` text and owner, the source's
    /// `main` through `at` with the content rows its events reference and the
    /// snapshots anchored on them, a directory without events for every branch
    /// `main` created by then, and an owner row for every Session file and
    /// every output path the source owns (ADR 013 D4). Opening the fork ends the
    /// copied lines that were still open at the cut. Rows are copied as stored,
    /// except grants: a fork is a new Session and does not inherit them. A source
    /// whose delete committed first is `Closed`. The runtime validates the copy
    /// when it builds the fork.
    ///
    /// The events at or before `at` never change, so their references and the
    /// content closure are read in bounded holds on read connections first.
    /// The copy then writes bounded transactions on its own connection and
    /// ends with the fork's session row: only that last transaction makes the
    /// fork visible, and the writer's commits and publications run between
    /// the others.
    pub async fn fork_session(
        &self,
        source: &str,
        fork: &str,
        at: u64,
        config: &str,
    ) -> Result<()> {
        let (references, arrays) = fork_references(&self.db, source, at).await?;
        let content: Vec<String> = content_closure(&self.db, source, references)
            .await?
            .into_iter()
            .collect();
        let (source, fork, config) = (source.to_owned(), fork.to_owned(), config.to_owned());
        let reset = fork.clone();
        let output_root = self.db.output_root.clone();
        let copied = self
            .db
            .run_copy(move |connection| {
                copy_fork(
                    connection,
                    &output_root,
                    &source,
                    &fork,
                    at,
                    &content,
                    &arrays,
                    &config,
                )
            })
            .await;
        if copied.is_ok() {
            // A fork's default branch is its root: the cache starts the fork
            // there, and forgets the source's entry nothing reads again (design
            // §5, §13).
            self.db
                .defaults
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(reset, ROOT_BRANCH_ID.into());
        }
        copied
    }

    /// The source record's configuration text, so a caller can copy it into
    /// another record without re-serializing the bytes.
    pub async fn session_config_text(&self, session_id: &str) -> Result<Option<String>> {
        let session = session_id.to_owned();
        self.db
            .run_read(move |connection| {
                connection
                    .query_row(
                        "SELECT config FROM agent_sessions WHERE session_id=?1",
                        [&session],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(error)
            })
            .await
    }

    /// The `session.delete` row step ([S5c §3.2](../../../../docs/design/appserver/session-deletion-and-fork.md#32-sequence)).
    /// One transaction removes what makes the Session visible — its file and
    /// output owners, grants, title, catalog, owner and session rows and its
    /// branch directories — then its events, snapshots and content go in
    /// bounded transactions, so the writer's commits and publications run
    /// between them. An interruption after the first transaction leaves
    /// unreachable rows of the id; repeating the delete removes them.
    async fn delete_session_rows(&self, session_id: &str) -> Result<()> {
        let session = session_id.to_owned();
        let released = self
            .db
            .run_copy(move |connection| drop_session(connection, &session))
            .await?;
        self.forget(session_id);
        self.admission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .failures
            .remove(session_id);
        if released > 0 {
            self.sweep_files.notify_one();
        }
        Ok(())
    }
}

/// Rows each copy transaction holds: enough to keep its commit short while
/// the number of commits stays small (#599).
const COPY_EVENTS: u64 = 256;
const COPY_SNAPSHOTS: u64 = 256;
const COPY_CONTENT: usize = 1024;

/// Runs `step` in one write transaction and lets the writer take SQLite's
/// write lock before the next one.
fn chunk<T>(connection: &mut Connection, step: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(error)?;
    let value = step(&tx)?;
    tx.commit().map_err(error)?;
    std::thread::sleep(Duration::from_millis(2));
    Ok(value)
}

/// Runs `step` with the admission's two phases (#2204): the first
/// transaction passes no output root, and when the legacy index is not empty
/// the transaction rolls back unwritten, the root resolves outside the write
/// transaction — this connection is the copy's own, so the resolution runs on
/// its blocking thread — and `resolved` keeps it for every later recheck of
/// the copy. A step that reports the need for a root after it was resolved
/// never wrote its transaction, so rolling it back loses nothing.
fn admission_chunk<T>(
    connection: &mut Connection,
    output_root: &Path,
    resolved: &mut Option<OutputRoot>,
    mut step: impl FnMut(&Connection, Option<&OutputRoot>) -> Result<(T, bool)>,
) -> Result<T> {
    loop {
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(error)?;
        let (value, needs) = step(&tx, resolved.as_ref())?;
        if !needs {
            tx.commit().map_err(error)?;
            std::thread::sleep(Duration::from_millis(2));
            return Ok(value);
        }
        if resolved.is_some() {
            return Err(error(
                "the admission needed the output root after it was resolved",
            ));
        }
        tx.rollback().map_err(error)?;
        *resolved = Some(output_root_destinations(output_root));
    }
}

/// Copies a fork's rows in bounded transactions; the final transaction
/// inserts the session row, so an interrupted copy leaves no Session.
///
/// A fork id that names a stored Session — byte-identical or only by case —
/// is refused inside the first chunk transaction, before its first write
/// (#2204): the refusal rolls that transaction back, so it writes nothing and
/// no cleanup runs — a cleanup would only ever run against rows the copy
/// itself committed, and that transaction is the copy's only failure point
/// ahead of its first commit. The cleanup of a copy refused later drops the
/// id's rows only while no Session of that exact id exists; one another
/// connection committed during the copy keeps the cleanup from deleting its
/// rows.
#[expect(
    clippy::too_many_arguments,
    reason = "one parameter per piece of the copy"
)]
fn copy_fork(
    connection: &mut Connection,
    output_root: &Path,
    source: &str,
    fork: &str,
    at: u64,
    content: &[String],
    arrays: &BTreeMap<String, u64>,
    config: &str,
) -> Result<()> {
    let committed = Cell::new(false);
    let copied = copy_fork_rows(
        connection,
        output_root,
        source,
        fork,
        at,
        content,
        arrays,
        config,
        &committed,
    );
    if copied.is_err() && committed.get() {
        match drop_fork_rows(connection, fork) {
            Ok(true) => {}
            Ok(false) => {
                tracing::error!(
                    session_id = fork,
                    "Incomplete fork rows were kept: a Session of that id was committed during the copy"
                )
            }
            Err(cleanup) => {
                tracing::error!(session_id = fork, error = %cleanup, "Incomplete fork rows were kept")
            }
        }
    }
    copied
}

/// Rejects `candidate` when a stored Session id collides with it: equals it
/// under the case-insensitive collation or shares its output directory under
/// a supported filesystem's identity rules. Byte-identical keeps the
/// duplicate's Storage error even when a case variant or a directory-shape
/// collision is stored beside it (#2204); a case-only variant and a
/// directory-shape collision are InvalidInput.
///
/// The directory comparison judges the legacy rows of the covering partial
/// index against `output_root`, resolved before the call because resolving
/// the root probes the filesystem and must never run inside a write
/// transaction. With `output_root` `None` only the indexed lookups run: an
/// empty index clears the candidate with no filesystem access at all, and a
/// nonempty one returns `true` — undecided — so the caller rolls back, resolves
/// the root outside the write lock, and runs the authoritative check again.
fn reject_conflicting_id(
    connection: &Connection,
    output_root: Option<&OutputRoot>,
    candidate: &str,
) -> Result<bool> {
    let conflicts = case_conflicts(connection, candidate)?;
    if conflicts.iter().any(|stored| stored == candidate) {
        return Err(error(format!("Session id {candidate} already exists")));
    }
    if !conflicts.is_empty() {
        return Err(AgentError::InvalidInput(format!(
            "Session id {candidate} differs from a stored one only by case"
        )));
    }
    let rows = non_ascii_word_conflicts(connection)?;
    if rows.is_empty() {
        return Ok(false);
    }
    let Some(root) = output_root else {
        return Ok(true);
    };
    for stored in rows {
        if shares_output_directory(root, &stored, candidate) {
            return Err(AgentError::InvalidInput(format!(
                "Session id {candidate} would share an output directory with stored Session {stored}"
            )));
        }
    }
    Ok(false)
}

/// Copies the rows; `committed` flips the moment the first chunk transaction
/// commits, so the caller can tell rows it may clean up apart from a refusal
/// that rolled back before the first write.
#[expect(
    clippy::too_many_arguments,
    reason = "one parameter per piece of the copy plus its commit report"
)]
fn copy_fork_rows(
    connection: &mut Connection,
    output_root: &Path,
    source: &str,
    fork: &str,
    at: u64,
    content: &[String],
    arrays: &BTreeMap<String, u64>,
    config: &str,
    committed: &Cell<bool>,
) -> Result<()> {
    let cut = sql_sequence(at)?;
    // Intermediate chunks need no sync of their own: the final transaction
    // runs with `synchronous=FULL` and its fsync covers every earlier frame.
    connection
        .pragma_update(None, "synchronous", "NORMAL")
        .map_err(error)?;
    let mut resolved = None;
    let mut branches = Vec::new();
    admission_chunk(connection, output_root, &mut resolved, |tx, root| {
        // The first conflict check shares this transaction's write lock with
        // the copy's first writes: a conflicting Session committed before the
        // transaction started is seen here, and none can commit before the
        // writes once the lock is held (#2204). A refusal rolls the chunk
        // back, so the copy writes nothing.
        if reject_conflicting_id(tx, root, fork)? {
            return Ok(((), true));
        }
        // A source that lost its root row has nothing to fork. Failing here,
        // before this chunk commits, leaves no fork behind: a retained source is
        // a storage error, and a deleted one is `Closed`.
        let (stored, rooted): (bool, bool) = tx
            .prepare(
                "SELECT EXISTS(SELECT 1 FROM agent_sessions WHERE session_id=?1), \
                 EXISTS(SELECT 1 FROM timeline_branches WHERE session_id=?1 AND branch_id=?2)",
            )
            .map_err(error)?
            .query_row(params![source, ROOT_BRANCH_ID], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .map_err(error)?;
        if !rooted {
            return Err(if stored {
                error("fork source has no root branch")
            } else {
                AgentError::Closed(source.to_owned())
            });
        }
        branches = tx
            .prepare("SELECT branch_id, info FROM timeline_branches WHERE session_id=?1")
            .map_err(error)?
            .query_map([source], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(error)?;
        for (id, info) in &branches {
            let parsed: BranchRecord = serde_json::from_str(info).map_err(error)?;
            let head = if id == ROOT_BRANCH_ID {
                cut
            } else if parsed.parent.as_deref() == Some(ROOT_BRANCH_ID)
                && parsed.create_anchor.is_some_and(|anchor| anchor <= at)
            {
                0
            } else {
                continue;
            };
            tx.execute(
                "INSERT INTO timeline_branches VALUES (?1, ?2, ?3, ?4)",
                params![fork, id, info, head],
            )
            .map_err(error)?;
            super::members::branch(tx, fork, id)?;
        }
        Ok(((), false))
    })?;
    committed.set(true);
    for (array, length) in arrays {
        let mut after = 0;
        while after < *length {
            let end = after.saturating_add(COPY_CONTENT as u64).min(*length);
            chunk(connection, |tx| {
                let copied=tx.execute("INSERT INTO timeline_array_elements(session_id,array_id,element_index,content_ref,array_length) SELECT ?2,array_id,element_index,content_ref,array_length FROM timeline_array_elements WHERE session_id=?1 AND array_id=?3 AND element_index>=?4 AND element_index<?5",params![source,fork,array,sql_sequence(after)?,sql_sequence(end)?]).map_err(error)?;
                if u64::try_from(copied).map_err(error)? != end - after {
                    return Err(error("incomplete array during fork"));
                }
                Ok(())
            })?;
            after = end;
        }
    }
    for hashes in content.chunks(COPY_CONTENT) {
        let hashes = serde_json::to_string(hashes).map_err(error)?;
        chunk(connection, |tx| {
            tx.execute(
                "INSERT INTO timeline_content (session_id, hash, kind, body) \
                 SELECT ?2, hash, kind, body FROM timeline_content \
                 WHERE session_id=?1 AND hash IN (SELECT value FROM json_each(?3))",
                params![source, fork, hashes],
            )
            .map_err(error)?;
            Ok(())
        })?;
    }
    let mut after = 0;
    while after < at {
        let end = (after + COPY_EVENTS).min(at);
        chunk(connection, |tx| {
            tx.execute(
                "INSERT INTO timeline_events (session_id, branch_id, sequence, last_sequence, kind, body, event_id, context_render, context_state) \
                 SELECT ?2, branch_id, sequence, last_sequence, kind, body, event_id, context_render, context_state FROM timeline_events \
                 WHERE session_id=?1 AND branch_id='main' AND sequence>?3 AND sequence<=?4",
                params![source, fork, sql_sequence(after)?, sql_sequence(end)?],
            )
            .map_err(error)?;
            let mut statement = tx.prepare("SELECT sequence,kind,body FROM timeline_events WHERE session_id=?1 AND branch_id='main' AND sequence>?2 AND sequence<=?3 ORDER BY sequence").map_err(error)?;
            let mut rows = statement
                .query(params![fork, sql_sequence(after)?, sql_sequence(end)?])
                .map_err(error)?;
            while let Some(row) = rows.next().map_err(error)? {
                super::text::row_through(
                    tx,
                    fork,
                    ROOT_BRANCH_ID,
                    read_sequence(row, 0).map_err(error)?,
                    &row.get::<_, String>(2).map_err(error)?,
                    at,
                )?;
                let kind: String = row.get(1).map_err(error)?;
                if output_row(&kind) {
                    super::identities::row(
                        tx,
                        fork,
                        ROOT_BRANCH_ID,
                        read_sequence(row, 0).map_err(error)?,
                        &row.get::<_, String>(2).map_err(error)?,
                        at,
                    )?;
                }
                super::members::row(
                    tx,
                    fork,
                    ROOT_BRANCH_ID,
                    &row.get::<_, String>(1).map_err(error)?,
                    &row.get::<_, String>(2).map_err(error)?,
                )?;
            }
            Ok(())
        })?;
        after = end;
    }
    let mut after = 0;
    while after < at {
        let end = (after + COPY_SNAPSHOTS).min(at);
        chunk(connection, |tx| {
            tx.execute(
                "INSERT INTO timeline_snapshots (session_id, branch_id, sequence, interpreter, event_id, state) \
                 SELECT ?2, branch_id, sequence, interpreter, event_id, state FROM timeline_snapshots \
                 WHERE session_id=?1 AND branch_id='main' AND sequence>?3 AND sequence<=?4",
                params![source, fork, sql_sequence(after)?, sql_sequence(end)?],
            )
            .map_err(error)?;
            Ok(())
        })?;
        after = end;
    }
    connection
        .pragma_update(None, "synchronous", "FULL")
        .map_err(error)?;
    admission_chunk(connection, output_root, &mut resolved, |tx, root| {
        // The first chunk's check covered the copy's start; this re-check
        // closes the race against an insertion committed while the chunks
        // copied (#2204).
        if reject_conflicting_id(tx, root, fork)? {
            return Ok(((), true));
        }
        // A fork is a new Session of the client that forked it, never its
        // source's origin (session classification §3.2).
        tx.execute(
            "INSERT INTO agent_sessions (session_id, config, created_at_ms, origin) \
             VALUES (?1, ?2, ?3, ?4)",
            params![
                fork,
                config,
                sql_sequence(dim_agent_runtime::core::unix_millis())?,
                SessionOrigin::Client.as_str()
            ],
        )
        .map_err(error)?;
        let stored: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM agent_sessions WHERE session_id=?1)",
                [source],
                |row| row.get(0),
            )
            .map_err(error)?;
        if !stored {
            return Err(AgentError::Closed(source.to_owned()));
        }
        let owner: Option<(String, u32)> = tx
            .query_row(
                "SELECT agent_id, protocol_version FROM session_owners WHERE session_id=?1",
                [source],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(error)?;
        if let Some((agent_id, protocol_version)) = owner {
            tx.execute(
                "INSERT INTO session_owners VALUES (?1, ?2, ?3)",
                params![fork, agent_id, protocol_version],
            )
            .map_err(error)?;
        }
        // The fork's own fact follows the copied facts in the transaction
        // that makes the fork visible, so F never exists without it (fork
        // §6.5). A fork at 0 copies nothing and starts like a new Session.
        if at > 0 {
            let forked = StoredEvent {
                event: Arc::new(AgentEvent {
                    id: uuid::Uuid::now_v7().to_string(),
                    sequence: at + 1,
                    create_at: dim_agent_runtime::core::unix_millis(),
                    tags: None,
                    parent_call_id: None,
                    kind: EventKind::SessionForked(SessionForkedData {}),
                }),
                trace: None,
                batch_end: at + 1,
            };
            let key = TimelineKey {
                session_id: fork.to_owned(),
                branch_id: ROOT_BRANCH_ID.into(),
            };
            let wire = codec::encode(&forked, std::iter::empty())?;
            super::text::event(tx, fork, ROOT_BRANCH_ID, at + 1, &wire.event)?;
            insert_event(
                tx,
                &key,
                at + 1,
                forked.event.kind.key(),
                forked.event.context_flags(),
                &Row::Event {
                    record: Box::new(wire),
                },
            )?;
            tx.execute(
                "UPDATE timeline_branches SET sequence = ?2 WHERE session_id = ?1 AND branch_id = 'main'",
                params![fork, sql_sequence(at + 1)?],
            )
            .map_err(error)?;
        }
        super::catalog::initialize_session_catalog(tx, fork)?;
        files::share(tx, source, fork).map_err(error)?;
        files::share_output(tx, source, fork).map_err(error)?;
        // A fork is a new Session and does not inherit grants (ADR 012 D1).
        Ok(((), false))
    })
}

/// The rows that make a Session visible: its file and output owners, grants,
/// title, catalog, owner and session rows and its branch directories.
fn drop_visible_rows(tx: &Connection, session: &str) -> Result<usize> {
    let released = files::release(tx, session).map_err(error)?;
    tx.execute(
        "UPDATE agent_sessions SET leader_session_id=NULL WHERE leader_session_id=?1
         AND CASE WHEN json_valid(config) THEN json_extract(config, '$.collaborationRole') END IS NOT 'member'",
        [session],
    )
    .map_err(error)?;
    for table in [
        "session_output_owners",
        "session_grants",
        "session_worktrees",
        "session_metadata",
        "session_catalog",
        "session_owners",
        "timeline_branches",
        "agent_sessions",
    ] {
        tx.execute(
            &format!("DELETE FROM {table} WHERE session_id=?1"),
            [session],
        )
        .map_err(error)?;
    }
    Ok(released)
}

/// The large Timeline tables of a Session, in bounded transactions. `owned`
/// gates each transaction together with its delete: a copy cleanup passes a
/// check that the id still names no stored Session, so rows another
/// connection commits under the id are never deleted; a delete passes no
/// gate.
fn drop_timeline_rows(
    connection: &mut Connection,
    session: &str,
    owned: impl Fn(&Connection) -> Result<bool>,
) -> Result<Option<()>> {
    for table in [
        "timeline_output_ids",
        "timeline_member_roots",
        "timeline_member_origins",
        "timeline_member_terminals",
        "timeline_member_nodes",
        "timeline_text",
        "timeline_text_tails",
        "timeline_snapshots",
        "timeline_events",
        "timeline_content",
        "timeline_array_elements",
    ] {
        loop {
            let Some(deleted) = chunk(connection, |tx| {
                if !owned(tx)? {
                    return Ok(None);
                }
                tx.execute(
                    &format!(
                        "DELETE FROM {table} WHERE rowid IN \
                         (SELECT rowid FROM {table} WHERE session_id=?1 LIMIT 256)"
                    ),
                    [session],
                )
                .map_err(error)
                .map(Some)
            })?
            else {
                return Ok(None);
            };
            if deleted == 0 {
                break;
            }
        }
    }
    Ok(Some(()))
}

/// Removes what makes a Session visible in one transaction, then its large
/// Timeline tables in bounded transactions.
fn drop_session(connection: &mut Connection, session: &str) -> Result<usize> {
    connection
        .pragma_update(None, "synchronous", "FULL")
        .map_err(error)?;
    let released = chunk(connection, |tx| drop_visible_rows(tx, session))?;
    // The Session is invisible now; a lost delete chunk only leaves
    // unreachable rows for a retry.
    connection
        .pragma_update(None, "synchronous", "NORMAL")
        .map_err(error)?;
    drop_timeline_rows(connection, session, |_| Ok(true))?;
    Ok(released)
}

/// The rows a failed fork copy committed, best effort. Every delete shares
/// its transaction with a check that the id still names no stored Session:
/// the copy is the only writer that ever wrote rows of the id without its
/// session row, so while that check holds the rows are provably the copy's
/// own. Once another connection has committed a Session of the id the rows
/// can no longer be told apart, so nothing more is deleted and the copy's
/// rows stay as unreachable rows of the id (#2204). Returns false when such
/// a Session stopped the cleanup.
fn drop_fork_rows(connection: &mut Connection, fork: &str) -> Result<bool> {
    let unclaimed = |connection: &Connection, id: &str| -> Result<bool> {
        connection
            .query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM agent_sessions WHERE session_id=?1)",
                [id],
                |row| row.get(0),
            )
            .map_err(error)
    };
    connection
        .pragma_update(None, "synchronous", "FULL")
        .map_err(error)?;
    if !chunk(connection, |tx| {
        if !unclaimed(tx, fork)? {
            return Ok(false);
        }
        drop_visible_rows(tx, fork)?;
        Ok(true)
    })? {
        return Ok(false);
    }
    connection
        .pragma_update(None, "synchronous", "NORMAL")
        .map_err(error)?;
    Ok(drop_timeline_rows(connection, fork, |tx| unclaimed(tx, fork))?.is_some())
}

/// The content rows the events of `source`'s `main` through `at` reference,
/// parsed in bounded holds on read connections.
async fn fork_references(
    db: &Arc<SqliteStorage>,
    source: &str,
    at: u64,
) -> Result<(BTreeSet<String>, BTreeMap<String, u64>)> {
    let mut references = BTreeSet::new();
    let mut arrays = BTreeMap::new();
    let mut after = 0;
    loop {
        let (session, start, limit) = (source.to_owned(), after, sql_sequence(at)?);
        let rows = db
            .run_read(move |connection| {
                let mut query = connection
                    .prepare_cached(
                        "SELECT last_sequence, body FROM timeline_events \
                         WHERE session_id=?1 AND branch_id='main' AND sequence>?2 AND sequence<=?3 \
                         ORDER BY sequence LIMIT 256",
                    )
                    .map_err(error)?;
                query
                    .query_map(params![session, sql_sequence(start)?, limit], |row| {
                        Ok((read_sequence(row, 0)?, row.get::<_, String>(1)?))
                    })
                    .map_err(error)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(error)
            })
            .await?;
        let Some((last, _)) = rows.last() else {
            break;
        };
        for (_, body) in &rows {
            let row: Row = serde_json::from_str(body).map_err(error)?;
            for wire in row.wires() {
                references.extend(wire.references().map(str::to_owned));
                for array in wire.array_references() {
                    if arrays
                        .insert(array.id.clone(), array.length)
                        .is_some_and(|length| length != array.length)
                    {
                        return Err(error("array references disagree on length"));
                    }
                }
            }
        }
        after = *last;
    }
    for (id, length) in &arrays {
        let array = super::arrays::Reference {
            id: id.clone(),
            length: *length,
        };
        let session = source.to_owned();
        db.run_read(move |connection| super::arrays::check(connection, &session, &array))
            .await?;
        let mut after = 0;
        while after < *length {
            let end = after.saturating_add(COPY_CONTENT as u64).min(*length);
            let (session, id) = (source.to_owned(), id.clone());
            let hashes = db
                .run_read(move |connection| {
                    let mut statement = connection
                        .prepare_cached("SELECT content_ref FROM timeline_array_elements WHERE session_id=?1 AND array_id=?2 AND element_index>=?3 AND element_index<?4 ORDER BY element_index")
                        .map_err(error)?;
                    let rows = statement.query_map(
                        params![session, id, sql_sequence(after)?, sql_sequence(end)?],
                        |row| row.get::<_, String>(0),
                    );
                    rows.map_err(error)?
                        .collect::<rusqlite::Result<Vec<_>>>()
                        .map_err(error)
                })
                .await?;
            if u64::try_from(hashes.len()).map_err(error)? != end - after {
                return Err(error("incomplete array during fork"));
            }
            references.extend(hashes);
            after = end;
        }
    }
    Ok((references, arrays))
}

/// The content rows the references reach through node parents, read in one
/// statement on a read connection.
async fn content_closure(
    db: &Arc<SqliteStorage>,
    source: &str,
    roots: BTreeSet<String>,
) -> Result<BTreeSet<String>> {
    if roots.is_empty() {
        return Ok(roots);
    }
    let (source, roots) = (
        source.to_owned(),
        serde_json::to_string(&roots).map_err(error)?,
    );
    db.run_read(move |connection| {
        let mut query = connection
            .prepare(
                "WITH RECURSIVE closure(hash) AS ( \
                   SELECT value FROM json_each(?2) \
                   UNION SELECT json_extract(c.body, '$.parent') FROM closure \
                     CROSS JOIN timeline_content c ON c.session_id=?1 AND c.hash=closure.hash \
                     WHERE c.kind='node' AND json_valid(c.body) AND json_type(c.body, '$.parent')='text') \
                 SELECT hash FROM closure",
            )
            .map_err(error)?;
        query
            .query_map(params![source, roots], |row| row.get::<_, String>(0))
            .map_err(error)?
            .collect::<rusqlite::Result<BTreeSet<_>>>()
            .map_err(error)
    })
    .await
}

impl TimelineStore for SqliteTimelineStore {
    fn query<'a>(
        &'a self,
        scope: &'a dim_agent_runtime::TimelineReadScope,
        query: &'a dim_agent_runtime::QuerySpec,
        page: Option<&'a dim_agent_runtime::QueryPage>,
    ) -> BoxFuture<'a, Result<dim_agent_runtime::QueryResult>> {
        Box::pin(async move {
            #[cfg(feature = "testing")]
            if let Some((_, failure)) = self
                .query_failure
                .lock()
                .unwrap()
                .take_if(|(through, _)| *through == scope.through)
            {
                return Err(error(failure));
            }
            let scope = scope.clone();
            let query = query.clone();
            let page = page.cloned();
            let cancel = tokio_util::sync::CancellationToken::new();
            let _guard = cancel.clone().drop_guard();
            let operation = cancel.clone();
            #[cfg(feature = "testing")]
            let statistics = self.query_statistics.clone();
            let mut reader = self.reader(RequestBodies::Rebuild);
            let (result, reader) = self
                .db
                .run_read_cancellable(cancel, move |connection| {
                    let result = super::query::execute(
                        connection,
                        &scope,
                        &query,
                        page.as_ref(),
                        &mut reader,
                        &operation,
                        #[cfg(feature = "testing")]
                        &statistics,
                    );
                    Ok((result, reader))
                })
                .await?;
            self.finish(reader);
            result
        })
    }

    fn create_session<'a>(
        &'a self,
        session_id: &'a str,
        config: &'a SessionConfig,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(
            self.db
                .create_session(session_id.to_owned(), config.clone()),
        )
    }
    fn rollback_session<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            // The release command drains the writer's queued batches of the
            // Session first; the rows then go in bounded transactions (#599).
            self.release_session(session_id).await?;
            self.delete_session_rows(session_id).await?;
            let session = session_id.to_owned();
            self.db
                .run(move |connection| {
                    connection
                        .execute(
                            "DELETE FROM session_launch_keys WHERE session_id=?1 AND published=0",
                            [session],
                        )
                        .map_err(error)?;
                    Ok(())
                })
                .await
        })
    }
    fn release_session<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let (done, wait) = tokio::sync::oneshot::channel();
            {
                let admission = self
                    .admission
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if admission.closed
                    || admission
                        .sender
                        .send(Command::Release {
                            session_id: session_id.into(),
                            done,
                        })
                        .is_err()
                {
                    return Ok(());
                }
            }
            wait.await.unwrap_or(Ok(()))
        })
    }
    fn session_config<'a>(
        &'a self,
        session_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<SessionConfig>>> {
        Box::pin(self.db.session_config(session_id.to_owned()))
    }
    fn branches<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, Result<Vec<StoredBranch>>> {
        Box::pin(self.db.branches(session_id.to_owned()))
    }
    fn head<'a>(&'a self, key: &'a TimelineKey) -> BoxFuture<'a, Result<u64>> {
        Box::pin(self.db.head(key.clone()))
    }
    fn batch_end<'a>(&'a self, key: &'a TimelineKey, sequence: u64) -> BoxFuture<'a, Result<()>> {
        Box::pin(self.db.batch_end(key.clone(), sequence))
    }
    fn batch_end_at<'a>(
        &'a self,
        key: &'a TimelineKey,
        sequence: u64,
    ) -> BoxFuture<'a, Result<u64>> {
        Box::pin(self.db.batch_end_at(key.clone(), sequence))
    }
    fn append(
        &self,
        key: TimelineKey,
        events: Vec<StoredEvent>,
        publish: PublishCallback,
    ) -> Result<()> {
        let admission = self
            .admission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if admission.closed {
            return Err(error("Timeline storage is closed"));
        }
        if let Some(failure) = admission.failures.get(&key.session_id) {
            return Err(failure.clone());
        }
        let requested = admission.sender.send(Command::Append(Pending {
            batch: TimelineBatch {
                key,
                events,
                #[cfg(test)]
                fault: None,
            },
            publish: Some(publish),
        }));
        drop(admission);
        requested.map_err(|failure| {
            if let Command::Append(mut pending) = failure.0 {
                pending.publish.take();
            }
            error("Timeline writer stopped")
        })
    }
    fn trace<'a>(
        &'a self,
        key: &'a TimelineKey,
        sequence: u64,
    ) -> BoxFuture<'a, Result<Option<TimelineTrace>>> {
        Box::pin(async move {
            let mut reader = self.reader(RequestBodies::Rebuild);
            let record = read_range(&self.db, &mut reader, key, sequence..=sequence, false)
                .await?
                .pop();
            self.finish(reader);
            Ok(record.and_then(|record| record.trace))
        })
    }
    fn save_snapshot<'a>(
        &'a self,
        key: &'a TimelineKey,
        snapshot: RecoverySnapshot,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let key = key.clone();
            self.db
                .run(move |connection| {
                    let sequence = sql_sequence(snapshot.sequence)?;
                    let anchor_id: Option<String> = connection
                        .prepare_cached(
                            "SELECT COALESCE(\
                                e.event_id, \
                                (SELECT o.event_id FROM timeline_output_ids o \
                                 WHERE o.session_id=e.session_id AND o.branch_id=e.branch_id \
                                   AND o.physical_sequence=e.sequence AND o.logical_sequence=e.sequence)\
                             ) FROM timeline_events e \
                             WHERE e.session_id=?1 AND e.branch_id=?2 AND e.sequence=?3",
                        )
                        .map_err(error)?
                        .query_row(params![key.session_id, key.branch_id, sequence], |row| {
                            row.get(0)
                        })
                        .optional()
                        .map_err(error)?
                        .flatten();
                    let Some(anchor_id) = anchor_id else {
                        return Err(error("snapshot anchor is missing"));
                    };
                    if anchor_id != snapshot.event_id {
                        return Err(error("snapshot anchor is not the identified event"));
                    }
                    connection
                        .prepare_cached(
                            "INSERT OR REPLACE INTO timeline_snapshots VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        )
                        .map_err(error)?
                        .execute(params![
                            key.session_id,
                            key.branch_id,
                            sequence,
                            snapshot.interpreter,
                            snapshot.event_id,
                            snapshot.state
                        ])
                        .map_err(error)?;
                    Ok(())
                })
                .await
        })
    }
    fn latest_snapshot<'a>(
        &'a self,
        key: &'a TimelineKey,
        through: u64,
        interpreter: &'a str,
    ) -> BoxFuture<'a, Result<Option<RecoverySnapshot>>> {
        Box::pin(async move {
            let key = key.clone();
            let interpreter = interpreter.to_owned();
            self.db.run_read(move |connection| {
                connection.query_row(
                    "SELECT s.sequence, s.event_id, s.interpreter, s.state FROM timeline_snapshots s JOIN timeline_events e ON e.session_id=s.session_id AND e.branch_id=s.branch_id AND e.sequence=s.sequence AND e.event_id=s.event_id WHERE s.session_id=?1 AND s.branch_id=?2 AND s.sequence<=?3 AND s.interpreter=?4 AND typeof(s.sequence)='integer' AND s.sequence>0 AND typeof(s.event_id)='text' AND typeof(s.state)='text' AND json_valid(e.body) AND json_extract(e.body, '$.record.event.id')=s.event_id AND json_extract(e.body, '$.record.event.sequence')=s.sequence ORDER BY s.sequence DESC LIMIT 1",
                    params![key.session_id, key.branch_id, sql_sequence(through)?, interpreter],
                    |row| {
                        Ok(RecoverySnapshot {
                            sequence: read_sequence(row, 0)?,
                            event_id: row.get(1)?,
                            interpreter: row.get(2)?,
                            state: row.get(3)?,
                        })
                    },
                )
                .optional()
                .map_err(error)
            }).await
        })
    }
}

fn directory_rows(connection: &Connection, session: &str) -> Result<Vec<StoredBranch>> {
    let rows = connection
        .prepare("SELECT branch_id, info, sequence FROM timeline_branches WHERE session_id=?1 ORDER BY branch_id")
        .map_err(error)?
        .query_map([session], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                read_sequence(row, 2)?,
            ))
        })
        .map_err(error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(error)?;
    let mut branches = BTreeMap::new();
    for (id, info, sequence) in &rows {
        let info: BranchRecord = serde_json::from_str(info).map_err(error)?;
        if info.id != *id {
            return Err(error("branch directory identity mismatch"));
        }
        branches.insert(
            id.clone(),
            StoredBranch {
                info,
                sequence: *sequence,
            },
        );
    }
    validate_directory(branches)
}

pub(super) fn validate_directory(
    branches: BTreeMap<String, StoredBranch>,
) -> Result<Vec<StoredBranch>> {
    let main = branches
        .get(ROOT_BRANCH_ID)
        .ok_or_else(|| error("Session main directory is missing"))?;
    if main.info.parent.is_some()
        || main.info.branch_point.is_some()
        || main.info.create_anchor.is_some()
        || main.info.title.is_some()
    {
        return Err(error("invalid main branch directory"));
    }
    for (id, branch) in &branches {
        if id == ROOT_BRANCH_ID {
            continue;
        }
        let parent = branch
            .info
            .parent
            .as_ref()
            .ok_or_else(|| error("child branch has no parent"))?;
        let anchor = branch
            .info
            .create_anchor
            .ok_or_else(|| error("child branch has no create anchor"))?;
        branch
            .info
            .branch_point
            .ok_or_else(|| error("child branch has no branch point"))?;
        let parent_branch = branches
            .get(parent)
            .ok_or_else(|| error("child branch parent is missing"))?;
        if anchor > parent_branch.sequence {
            return Err(error("child branch references future create anchor"));
        }
        let mut seen = BTreeSet::new();
        let mut cursor = Some(id);
        while let Some(current) = cursor {
            if !seen.insert(current) {
                return Err(error("branch directory cycle"));
            }
            cursor = branches
                .get(current)
                .ok_or_else(|| error("child branch ancestor is missing"))?
                .info
                .parent
                .as_ref();
        }
    }
    Ok(branches.into_values().collect())
}

#[cfg(test)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_waits_for_a_copy_whose_waiter_was_aborted() {
    let directory = std::env::temp_dir().join(format!("dim-copy-close-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).unwrap();
    let db = SqliteStorage::open(directory.join("dimcode.sqlite")).unwrap();
    let (entered, ready) = tokio::sync::oneshot::channel();
    let (release, blocked) = std::sync::mpsc::channel();
    let copying = {
        let db = db.clone();
        tokio::spawn(async move {
            db.run_copy(move |connection| {
                let _ = entered.send(());
                blocked
                    .recv_timeout(Duration::from_secs(10))
                    .expect("the copy is released");
                connection
                    .execute_batch("PRAGMA user_version = 77")
                    .map_err(error)
            })
            .await
        })
    };
    ready.await.unwrap();
    copying.abort();
    let _ = copying.await;
    let closing = {
        let db = db.clone();
        tokio::spawn(async move { db.close().await })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !closing.is_finished(),
        "close returned while the aborted copy was still running"
    );
    release.send(()).unwrap();
    closing.await.unwrap().unwrap();
    let connection = Connection::open(directory.join("dimcode.sqlite")).unwrap();
    let version: i64 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, 77, "the copy committed before close returned");
    drop(connection);
    std::fs::remove_dir_all(directory).unwrap();
}

#[cfg(test)]
#[tokio::test]
async fn a_read_sees_the_last_commit_while_a_write_transaction_is_open() {
    let directory =
        std::env::temp_dir().join(format!("dim-read-snapshot-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).unwrap();
    let db = SqliteStorage::open(directory.join("dimcode.sqlite")).unwrap();
    db.run(|connection| {
        connection
            .execute(
                "INSERT INTO settings_documents (source, version, document, imported_revision) \
                 VALUES ('user/test', 1, 'before', 'revision')",
                [],
            )
            .map_err(error)?;
        Ok(())
    })
    .await
    .unwrap();
    let (entered, ready) = tokio::sync::oneshot::channel();
    let (release, blocked) = std::sync::mpsc::channel();
    let writing = {
        let db = db.clone();
        tokio::spawn(async move {
            db.run(move |connection| {
                connection.execute_batch("BEGIN IMMEDIATE").map_err(error)?;
                connection
                    .execute(
                        "UPDATE settings_documents SET document='after' WHERE source='user/test'",
                        [],
                    )
                    .map_err(error)?;
                let _ = entered.send(());
                blocked
                    .recv_timeout(Duration::from_secs(10))
                    .expect("the write transaction is released");
                connection.execute_batch("COMMIT").map_err(error)
            })
            .await
        })
    };
    ready.await.unwrap();
    let document: String = db
        .run_read(|connection| {
            connection
                .query_row(
                    "SELECT document FROM settings_documents WHERE source='user/test'",
                    [],
                    |row| row.get(0),
                )
                .map_err(error)
        })
        .await
        .unwrap();
    assert_eq!(
        document, "before",
        "a read sees the last commit, not the open transaction"
    );
    release.send(()).unwrap();
    writing.await.unwrap().unwrap();
    let document: String = db
        .run_read(|connection| {
            connection
                .query_row(
                    "SELECT document FROM settings_documents WHERE source='user/test'",
                    [],
                    |row| row.get(0),
                )
                .map_err(error)
        })
        .await
        .unwrap();
    assert_eq!(document, "after");
    db.close().await.unwrap();
    std::fs::remove_dir_all(directory).unwrap();
}

#[cfg(test)]
#[tokio::test]
async fn storage_panic_flow_preserves_connection_and_settles_accepted_batches() {
    use dim_agent_runtime::{Timeline, core::close_timeline};
    use dim_agent_types::{EventDraft, InputMessageData};
    struct CallbackResource {
        store: Arc<SqliteTimelineStore>,
        released: Arc<std::sync::atomic::AtomicBool>,
    }
    impl Drop for CallbackResource {
        fn drop(&mut self) {
            self.released.store(
                self.store.admission.try_lock().is_ok(),
                std::sync::atomic::Ordering::SeqCst,
            );
        }
    }
    tokio::time::timeout(Duration::from_secs(10), async {
        let directory = std::env::temp_dir().join(format!("dim-storage-panic-{}", uuid::Uuid::new_v4()));
        let db = SqliteStorage::open(directory.join("dimcode.sqlite")).unwrap();
        let failed = db.run::<()>(|connection| {
            connection.execute_batch("BEGIN IMMEDIATE; INSERT INTO settings_documents VALUES ('panic',1,'{}','test')").unwrap();
            panic!("injected SQLite operation panic");
        }).await;
        assert!(matches!(failed, Err(AgentError::Storage(message)) if message.contains("SQLite operation panicked: injected SQLite operation panic")));
        assert_eq!(db.run(|connection| connection.query_row("SELECT count(*) FROM settings_documents", [], |row| row.get::<_, i64>(0)).map_err(error)).await.unwrap(), 0);
        let store = SqliteTimelineStore::new(db.clone());
        for session in ["healthy", "prepare", "write", "rollback"] {
            store.create_session(session, &SessionConfig::default()).await.unwrap();
        }
        let key = |session: &str| TimelineKey { session_id: session.into(), branch_id: "main".into() };
        let record = |sequence| StoredEvent {
            event: Arc::new(AgentEvent {
                id: uuid::Uuid::new_v4().to_string(),
                sequence,
                create_at: dim_agent_runtime::core::unix_millis(),
                tags: None,
                parent_call_id: None,
                kind: EventKind::InputMessage(InputMessageData::text("saved", None)),
            }),
            trace: None,
            batch_end: sequence,
        };
        store.append(key("healthy"), vec![record(1)], Box::new(|result| {
            result.unwrap();
            panic!("injected publication callback panic");
        })).unwrap();
        let (published, publication) = tokio::sync::oneshot::channel();
        store.append(key("healthy"), vec![record(2)], Box::new(move |result| { let _ = published.send(result); })).unwrap();
        publication.await.unwrap().unwrap();
        assert_eq!(store.head(&key("healthy")).await.unwrap(), 2);

        for (index, phase) in ["prepare", "write"].into_iter().enumerate() {
            let (failed, failure) = tokio::sync::oneshot::channel();
            let (healthy, publication) = tokio::sync::oneshot::channel();
            let fault: fn(&str) = if phase == "prepare" {
                |phase| { if phase == "prepare" { panic!("injected preparation panic"); } }
            } else {
                |phase| { if phase == "write" { panic!("injected transaction panic"); } }
            };
            {
                let _connection = db.connection.lock().unwrap();
                let (done, _) = tokio::sync::oneshot::channel();
                let admission = store.admission.lock().unwrap();
                admission.sender.send(Command::Rollback { session_id: "barrier".into(), done, fault: None }).unwrap();
                admission.sender.send(Command::Append(Pending {
                    batch: TimelineBatch {
                        key: key(phase),
                        events: vec![record(1)],
                        fault: Some(fault),
                    },
                    publish: Some(Box::new(move |result| { let _ = failed.send(result); })),
                })).unwrap();
                drop(admission);
                store.append(key("healthy"), vec![record(index as u64 + 3)], Box::new(move |result| { let _ = healthy.send(result); })).unwrap();
            }
            let failure = failure.await.unwrap().unwrap_err();
            assert!(matches!(failure, AgentError::Storage(message) if message.contains("injected") && message.contains("panic")));
            publication.await.unwrap().unwrap();
            assert_eq!(store.head(&key(phase)).await.unwrap(), 0, "a panicking write must leave no durable prefix");
            assert_eq!(store.head(&key("healthy")).await.unwrap(), index as u64 + 3);
            let (unexpected, unaccepted) = tokio::sync::oneshot::channel();
            let callback = Box::new(move |_| {
                let _ = unexpected.send(());
            });
            assert!(store.append(key(phase), vec![record(1)], callback).is_err());
            assert!(unaccepted.await.is_err(), "a rejected append must not invoke its callback");
        }
        let (done, rollback) = tokio::sync::oneshot::channel();
        store.admission.lock().unwrap().sender.send(Command::Rollback {
            session_id: "rollback".into(), done,
            fault: Some(|| panic!("injected rollback panic")),
        }).unwrap();
        assert!(matches!(rollback.await.unwrap(), Err(AgentError::Storage(message)) if message.contains("injected rollback panic")));
        assert!(store.session_config("rollback").await.unwrap().is_some());
        let (recovered, publication) = tokio::sync::oneshot::channel();
        store.append(key("rollback"), vec![record(1)], Box::new(move |result| { let _ = recovered.send(result); })).unwrap();
        publication.await.unwrap().unwrap();
        store.rollback_session("rollback").await.unwrap();
        assert!(store.session_config("rollback").await.unwrap().is_none());
        let (healthy, publication) = tokio::sync::oneshot::channel();
        store.append(key("healthy"), vec![record(5)], Box::new(move |result| { let _ = healthy.send(result); })).unwrap();
        publication.await.unwrap().unwrap();
        assert_eq!(store.head(&key("healthy")).await.unwrap(), 5);
        let poisoned = store.clone();
        assert!(thread::spawn(move || {
            let _admission = poisoned.admission.lock().unwrap();
            panic!("injected admission panic");
        }).join().is_err());
        store.release_session("healthy").await.unwrap();
        assert_eq!(store.head(&key("healthy")).await.unwrap(), 5);
        store.close().await.unwrap();
        assert_eq!(db.run(|connection| connection.query_row("SELECT count(*) FROM timeline_events", [], |row| row.get::<_, i64>(0)).map_err(error)).await.unwrap(), 5);
        let store = SqliteTimelineStore::new(db.clone());
        for session in ["first", "failed", "queued"] {
            store.create_session(session, &SessionConfig::default()).await.unwrap();
        }
        let timeline = Timeline::new(Ctx::root().unwrap(), key("failed"), vec![], store.clone());
        let (first, committed) = tokio::sync::oneshot::channel();
        let (queued, rejected) = tokio::sync::oneshot::channel();
        {
            let _connection = db
                .connection
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let callback = Box::new(move |result| {
                let _ = first.send(result);
            });
            store.append(key("first"), vec![record(1)], callback).unwrap();
            assert!(store.admission.lock().unwrap().sender.send(Command::Panic).is_ok());
            timeline.append(EventDraft::new(EventKind::InputMessage(InputMessageData::text("pending", None)))).unwrap();
            store.append(key("queued"), vec![record(1)], Box::new(move |result| { let _ = queued.send(result); })).unwrap();
        }
        committed.await.unwrap().unwrap();
        assert!(rejected.await.unwrap().is_err(), "an accepted callback must receive an error, not disappear");
        assert!(close_timeline(&timeline).await.is_err());
        let (unexpected, unaccepted) = tokio::sync::oneshot::channel();
        let released = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let resource = CallbackResource { store: store.clone(), released: released.clone() };
        assert!(store.append(key("queued"), vec![record(1)], Box::new(move |_| { drop(resource); let _ = unexpected.send(()); })).is_err());
        assert!(unaccepted.await.is_err(), "a rejected append must not invoke its callback");
        assert!(released.load(std::sync::atomic::Ordering::SeqCst), "rejected callback resources must be released outside admission");
        assert!(store.close().await.is_err());
        assert_eq!(db.run(|connection| connection.query_row("SELECT count(*) FROM timeline_events", [], |row| row.get::<_, i64>(0)).map_err(error)).await.unwrap(), 6);
        db.close().await.unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }).await.expect("panic recovery and close must not hang");
}

#[cfg(test)]
#[tokio::test]
async fn release_flow_preserves_history_and_tolerates_a_stopped_writer() {
    use std::{
        future::Future,
        task::{Context, Waker},
    };
    let directory = std::env::temp_dir().join(format!("dim-release-{}", uuid::Uuid::new_v4()));
    let db = SqliteStorage::open(directory.join("dimcode.sqlite")).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    store
        .create_session("session", &SessionConfig::default())
        .await
        .unwrap();
    let key = TimelineKey {
        session_id: "session".into(),
        branch_id: "main".into(),
    };
    let record = |sequence| StoredEvent {
        event: Arc::new(AgentEvent {
            id: uuid::Uuid::new_v4().to_string(),
            sequence,
            create_at: dim_agent_runtime::core::unix_millis(),
            tags: None,
            parent_call_id: None,
            kind: EventKind::InputMessage(dim_agent_types::InputMessageData::text("saved", None)),
        }),
        trace: None,
        batch_end: sequence,
    };
    let (done, published) = tokio::sync::oneshot::channel();
    store
        .append(
            key.clone(),
            vec![record(1)],
            Box::new(move |result| {
                let _ = done.send(result);
            }),
        )
        .unwrap();
    published.await.unwrap().unwrap();
    store.release_session("session").await.unwrap();
    store.release_session("session").await.unwrap();
    store.release_session("unknown").await.unwrap();
    let mut release = Box::pin(store.release_session("session"));
    let (done, pending) = tokio::sync::oneshot::channel();
    {
        let _connection = db.connection.lock().unwrap();
        store
            .append(
                key.clone(),
                vec![record(2)],
                Box::new(move |result| {
                    let _ = done.send(result);
                }),
            )
            .unwrap();
        assert!(
            store
                .admission
                .lock()
                .unwrap()
                .sender
                .send(Command::Close)
                .is_ok()
        );
        assert!(
            release
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
    }
    release.await.unwrap();
    pending.await.unwrap().unwrap();
    store.release_session("session").await.unwrap();
    assert_eq!(store.head(&key).await.unwrap(), 2);
    assert_eq!(
        store.read_stored_page(&key, 0, 2, 2).await.unwrap().len(),
        2
    );
    assert!(store.close().await.is_err());
    store.release_session("session").await.unwrap();
    db.close().await.unwrap();
    std::fs::remove_dir_all(directory).unwrap();
}

#[cfg(test)]
#[tokio::test]
async fn read_stored_page_preserves_trace_id_and_batch_end_across_128_event_boundary() {
    use dim_agent_runtime::TraceStep;
    use dim_agent_types::{EventDraft, InputMessageData};

    let directory =
        std::env::temp_dir().join(format!("dim-read-stored-page-{}", uuid::Uuid::new_v4()));
    let db = SqliteStorage::open(directory.join("dimcode.sqlite")).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    store
        .create_session("session", &SessionConfig::default())
        .await
        .unwrap();
    let key = TimelineKey {
        session_id: "session".into(),
        branch_id: ROOT_BRANCH_ID.into(),
    };
    let trace_for = |id: &str, step: &str| TimelineTrace {
        event_id: id.into(),
        original: EventDraft::new(EventKind::InputMessage(InputMessageData::text(
            "before", None,
        ))),
        steps: vec![TraceStep {
            handler: step.into(),
            result: Some(EventDraft::new(EventKind::InputMessage(
                InputMessageData::text("after", None),
            ))),
        }],
    };
    let batch: Vec<StoredEvent> = (1..=130)
        .map(|sequence| {
            let id = format!("main-{sequence}");
            StoredEvent {
                event: Arc::new(AgentEvent {
                    id: id.clone(),
                    sequence,
                    create_at: sequence,
                    tags: None,
                    parent_call_id: None,
                    kind: EventKind::InputMessage(InputMessageData::text("after", None)),
                }),
                trace: (sequence == 129).then(|| trace_for(&id, "cross-page")),
                batch_end: 130,
            }
        })
        .collect();
    let tail = StoredEvent {
        event: Arc::new(AgentEvent {
            id: "main-131".into(),
            sequence: 131,
            create_at: 131,
            tags: None,
            parent_call_id: None,
            kind: EventKind::InputMessage(InputMessageData::text("after", None)),
        }),
        trace: Some(trace_for("main-131", "second-page")),
        batch_end: 131,
    };
    for records in [batch, vec![tail]] {
        let (done, wait) = tokio::sync::oneshot::channel();
        store
            .append(
                key.clone(),
                records,
                Box::new(move |result| {
                    let _ = done.send(result);
                }),
            )
            .unwrap();
        wait.await.unwrap().unwrap();
    }

    let first_page = store.read_stored_page(&key, 0, 128, 131).await.unwrap();
    assert_eq!(first_page.len(), 130);
    assert_eq!(first_page[128].event.id, "main-129");
    assert_eq!(first_page[128].batch_end, 130);
    assert_eq!(
        serde_json::to_value(&first_page[128].trace).unwrap(),
        serde_json::to_value(Some(trace_for("main-129", "cross-page"))).unwrap()
    );
    let second_page = store.read_stored_page(&key, 130, 128, 131).await.unwrap();
    assert_eq!(second_page.len(), 1);
    assert_eq!(second_page[0].event.id, "main-131");
    assert_eq!(second_page[0].batch_end, 131);
    assert_eq!(
        serde_json::to_value(&second_page[0].trace).unwrap(),
        serde_json::to_value(Some(trace_for("main-131", "second-page"))).unwrap()
    );

    store.close().await.unwrap();
    db.close().await.unwrap();
    std::fs::remove_dir_all(directory).unwrap();
}
