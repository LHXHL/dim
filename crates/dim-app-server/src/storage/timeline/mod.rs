use super::{
    SqliteStorage, WorktreeDirectory,
    codec::{
        self, CONTENT_BUDGET_BYTES, ContentRow, ListReferences, Previous, Reader, RequestBodies,
        Values, WireEvent,
    },
    files,
    fork_chain::{ChainEvent, FlatEvent, Flattener},
    metadata::Titles,
    postgres::{PostgresStorage, PostgresTimelineStore},
    sqlite::{LaunchKeyInput, error, record_launch_key},
};
use crate::protocol::SessionOrigin;
use dim_agent_capabilities::{
    host::SessionFiles,
    permission::file_access::{
        WorktreeAssociation, WorktreeAssociationError, WorktreeAssociations,
    },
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
    grant::{GrantKind, GrantMode, SessionGrant, WorkspaceGrant},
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
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

mod fork;
mod output_paths;
mod rows;
mod session_store;
#[cfg(test)]
mod tests;
use fork::*;
use output_paths::*;
pub(in crate::storage) use output_paths::{
    OutputRoot, origin_from_stored, output_root_destinations, shares_output_directory,
    stored_origin,
};
pub use rows::insert_imported_event;
pub(in crate::storage) use rows::read_range;
use rows::*;
pub(in crate::storage) use rows::{
    Row, insert_timeline_event_row, output_row, read_sequence, sql_sequence,
};
pub(in crate::storage) use session_store::SessionBackend;
pub use session_store::*;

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

#[cfg(feature = "testing")]
pub mod testing {
    use super::{EventKind, StoredEvent, TimelineKey};
    use std::path::PathBuf;
    use std::sync::{Arc, Condvar, Mutex};
    use tokio::sync::mpsc;

    static FAIL_CREATION_RECORD: Mutex<Vec<String>> = Mutex::new(Vec::new());

    pub fn fail_creation_record(session_id: &str) {
        FAIL_CREATION_RECORD
            .lock()
            .unwrap()
            .push(session_id.to_owned());
    }

    pub(super) fn take_creation_record_failure(session_id: &str) -> bool {
        let mut sessions = FAIL_CREATION_RECORD.lock().unwrap();
        let Some(index) = sessions.iter().position(|id| id == session_id) else {
            return false;
        };
        sessions.swap_remove(index);
        true
    }

    enum Publication {
        Kind(String),
        AppliedInput(String),
    }

    type Hold = (
        String,
        String,
        Publication,
        mpsc::UnboundedSender<()>,
        Arc<(Mutex<bool>, Condvar)>,
    );
    static HOLDS: Mutex<Vec<Hold>> = Mutex::new(Vec::new());

    pub struct HeldPublication {
        arrived: mpsc::UnboundedReceiver<()>,
        release: Arc<(Mutex<bool>, Condvar)>,
    }
    impl HeldPublication {
        pub async fn arrived(&mut self) {
            let _ = self.arrived.recv().await;
        }
        pub fn release(&self) {
            let (released, wake) = &*self.release;
            *released.lock().unwrap() = true;
            wake.notify_all();
        }
    }
    impl Drop for HeldPublication {
        fn drop(&mut self) {
            self.release();
            HOLDS
                .lock()
                .unwrap()
                .retain(|(.., release)| !Arc::ptr_eq(release, &self.release));
        }
    }

    pub fn hold_publication(session_id: &str, branch_id: &str, kind: &str) -> HeldPublication {
        hold(session_id, branch_id, Publication::Kind(kind.to_owned()))
    }

    pub fn hold_input_applied(
        session_id: &str,
        branch_id: &str,
        input_id: &str,
    ) -> HeldPublication {
        hold(
            session_id,
            branch_id,
            Publication::AppliedInput(input_id.to_owned()),
        )
    }

    fn hold(session_id: &str, branch_id: &str, target: Publication) -> HeldPublication {
        let (arrived, arrivals) = mpsc::unbounded_channel();
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        HOLDS.lock().unwrap().push((
            session_id.to_owned(),
            branch_id.to_owned(),
            target,
            arrived,
            release.clone(),
        ));
        HeldPublication {
            arrived: arrivals,
            release,
        }
    }

    pub(super) fn publication(key: &TimelineKey, events: &[StoredEvent]) {
        let found = {
            let mut holds = HOLDS.lock().unwrap();
            let Some(index) = holds.iter().position(|(session, branch, target, ..)| {
                session == &key.session_id
                    && branch == &key.branch_id
                    && events.iter().any(|record| match target {
                        Publication::Kind(kind) => record.event.kind.key() == kind,
                        Publication::AppliedInput(id) => matches!(
                            &record.event.kind,
                            EventKind::InputApplied(data) if &data.input_id == id
                        ),
                    })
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

    pub struct RootResolutionWatch {
        output_root: PathBuf,
        arrivals: mpsc::UnboundedReceiver<()>,
        release: Arc<(Mutex<bool>, Condvar)>,
    }
    impl RootResolutionWatch {
        pub async fn arrived(&mut self) {
            let _ = self.arrivals.recv().await;
        }
        pub fn count(&mut self) -> usize {
            let mut count = 0;
            while self.arrivals.try_recv().is_ok() {
                count += 1;
            }
            count
        }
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

    pub fn observe_root_resolutions(output_root: PathBuf) -> RootResolutionWatch {
        watch(output_root, true)
    }

    pub fn hold_root_resolutions(output_root: PathBuf) -> RootResolutionWatch {
        watch(output_root, false)
    }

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

pub struct SqliteTimelineStore {
    pub(super) db: Arc<SqliteStorage>,
    content_budget: usize,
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
pub(super) type Memo = BTreeMap<String, BTreeMap<String, MemoEntry>>;
pub(super) struct MemoEntry {
    sequence: u64,
    request: Weak<ModelRequest>,
    refs: ListReferences,
}
struct Prepared {
    lists: Vec<Vec<Vec<Option<ListReferences>>>>,
    content: Vec<ContentRow>,
    last: BTreeMap<String, (u64, Arc<ModelRequest>, ListReferences)>,
}
#[derive(Default)]
struct Round {
    requests: BTreeMap<String, Vec<Previous>>,
    created: BTreeMap<String, (String, u64)>,
    fresh: HashMap<String, Option<String>>,
}
impl SqliteTimelineStore {
    pub fn new(db: Arc<SqliteStorage>) -> Arc<Self> {
        Self::start(db, CONTENT_BUDGET_BYTES, true, ROUND_WINDOW)
    }
    #[cfg(feature = "testing")]
    pub fn with_content_budget(db: Arc<SqliteStorage>, bytes: usize) -> Arc<Self> {
        Self::start(db, bytes, true, ROUND_WINDOW)
    }
    #[cfg(feature = "testing")]
    pub fn without_writer_memo(db: Arc<SqliteStorage>) -> Arc<Self> {
        Self::start(db, CONTENT_BUDGET_BYTES, false, ROUND_WINDOW)
    }
    #[cfg(feature = "testing")]
    pub fn with_round_window(db: Arc<SqliteStorage>, window: Duration) -> Arc<Self> {
        Self::start(db, CONTENT_BUDGET_BYTES, true, window)
    }
    #[cfg(feature = "testing")]
    pub fn take_round_deadlines(&self) -> Vec<Option<Instant>> {
        std::mem::take(&mut *self.round_deadlines.lock().unwrap())
    }
    #[cfg(feature = "testing")]
    pub fn take_node_loads(&self) -> codec::NodeLoads {
        std::mem::take(&mut *self.node_loads.lock().unwrap())
    }
    #[cfg(feature = "testing")]
    pub fn fail_query_at(&self, through: u64, failure: rusqlite::Error) {
        *self.query_failure.lock().unwrap() = Some((through, failure));
    }
    #[cfg(feature = "testing")]
    pub fn record_query_statistics(&self) {
        *self.query_statistics.lock().unwrap() = Some(Vec::new());
    }
    #[cfg(feature = "testing")]
    pub fn take_query_statistics(&self) -> Vec<super::query::QueryStatementStats> {
        self.query_statistics
            .lock()
            .unwrap()
            .take()
            .unwrap_or_default()
    }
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
    fn reader(&self, request_bodies: RequestBodies) -> Reader {
        let binary_hashes = self.db.format >= super::sqlite::FORMAT_BEFORE_CONTENT_COMPRESSION;
        let encoded = self.db.format > super::sqlite::FORMAT_BEFORE_CONTENT_COMPRESSION;
        match request_bodies {
            RequestBodies::Rebuild => {
                Reader::with_format(self.content_budget, binary_hashes, encoded)
            }
            RequestBodies::Unused => Reader::without_request_bodies_with_format(
                self.content_budget,
                binary_hashes,
                encoded,
            ),
        }
    }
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
        let v62 = self.format >= super::sqlite::FORMAT_BEFORE_CONTENT_COMPRESSION;
        let row = self
            .run_read(move |connection| {
                let sql = if v62 {
                    "SELECT last_sequence, \
                            CASE WHEN sequence = last_sequence OR ?3 >= last_sequence \
                                 THEN batch_end \
                                 ELSE COALESCE( \
                                   json_extract(body, '$.records[' || (?3 - sequence) || '].batch_end'), \
                                   last_sequence) \
                            END \
                     FROM timeline_events \
                     WHERE session_id = ?1 AND branch_id = ?2 AND sequence <= ?3 \
                     ORDER BY sequence DESC LIMIT 1"
                } else {
                    "SELECT last_sequence, COALESCE(CASE json_extract(body, '$.encoding') \
                           WHEN 'event' THEN json_extract(body, '$.record.batch_end') \
                           ELSE (SELECT json_extract(value, '$.batch_end') \
                                 FROM json_each(body, '$.records') \
                                 WHERE json_extract(value, '$.event.sequence') = ?3) \
                         END, last_sequence) \
                     FROM timeline_events \
                     WHERE session_id = ?1 AND branch_id = ?2 AND sequence <= ?3 \
                     ORDER BY sequence DESC LIMIT 1"
                };
                connection
                    .prepare_cached(sql)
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
        let started =
            tracing::enabled!(target: "dim_app_server::startup_timing", tracing::Level::TRACE)
                .then(std::time::Instant::now);
        let mut guard = self
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let acquired = started.map(|_| std::time::Instant::now());
        let connection = guard
            .as_mut()
            .ok_or_else(|| error("SQLite storage is closed"))?;
        let result = transaction(connection, &self.path, sessions);
        let hold_us = acquired.map(|acquired| acquired.elapsed().as_micros());
        drop(guard);
        if let (Some(started), Some(acquired), Some(hold_us)) = (started, acquired, hold_us) {
            tracing::trace!(
                target: "dim_app_server::startup_timing",
                parent: None,
                access = "timeline_write",
                queue_us = 0u128,
                acquire_us = (acquired - started).as_micros(),
                hold_us,
                "sqlite.connection"
            );
        }
        result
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
    fn encode_list(
        &self,
        session: &str,
        request: &Arc<ModelRequest>,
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
        codec::encode_list_sqlite(request, keep, parent, previous, content, &mut round.fresh)
    }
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
            "timeline_text_watermarks",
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

impl SqliteTimelineStore {
    pub(in crate::storage) async fn query_at_head(
        &self,
        key: &TimelineKey,
        query: &dim_agent_runtime::QuerySpec,
        page: Option<&dim_agent_runtime::QueryPage>,
    ) -> Result<dim_agent_runtime::TimelineQueryReply> {
        query.validate(page)?;
        if page.is_some_and(|page| page.after.is_some()) {
            return Err(AgentError::InvalidInput(
                "continued queries require the original through".into(),
            ));
        }
        let key = key.clone();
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
                struct ReadSnapshot<'a>(&'a mut Connection);
                impl Drop for ReadSnapshot<'_> {
                    fn drop(&mut self) {
                        let _ = self.0.execute_batch("ROLLBACK");
                    }
                }
                connection.execute_batch("BEGIN DEFERRED").map_err(error)?;
                let snapshot = ReadSnapshot(connection);
                let head = rows::head(snapshot.0, &key)?;
                let scope = dim_agent_runtime::TimelineReadScope {
                    segments: vec![dim_agent_runtime::TimelineReadSegment {
                        branch_id: key.branch_id.clone(),
                        from: 1,
                        through: head,
                        stored_through: head,
                        tail: Vec::new(),
                    }],
                    key,
                    through: head,
                };
                let result = super::query::execute(
                    snapshot.0,
                    &scope,
                    &query,
                    page.as_ref(),
                    &mut reader,
                    &operation,
                    #[cfg(feature = "testing")]
                    &statistics,
                )
                .map(|reply| dim_agent_runtime::TimelineQueryReply {
                    through: head,
                    result: reply.result,
                    next: reply.next,
                });
                drop(snapshot);
                Ok((result, reader))
            })
            .await?;
        self.finish(reader);
        result
    }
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
                    let (uuid_id, event_id) = super::compact::encode_event_id(&snapshot.event_id);
                    let anchor: Option<(i64, Vec<u8>)> = connection
                        .prepare_cached(
                            "SELECT e.uuid_id, e.event_id FROM timeline_events e \
                             WHERE e.session_id=?1 AND e.branch_id=?2 AND e.sequence=?3 AND e.event_id IS NOT NULL",
                        )
                        .map_err(error)?
                        .query_row(params![key.session_id, key.branch_id, sequence], |row| {
                            Ok((row.get(0)?, row.get(1)?))
                        })
                        .optional()
                        .map_err(error)?;
                    let Some((anchor_uuid, anchor_bytes)) = anchor else {
                        return Err(error("snapshot anchor is missing"));
                    };
                    if anchor_uuid != uuid_id || anchor_bytes != event_id {
                        return Err(error("snapshot anchor is not the identified event"));
                    }
                    connection
                        .prepare_cached(
                            "INSERT OR REPLACE INTO timeline_snapshots (session_id, branch_id, sequence, interpreter, uuid_id, event_id, state) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        )
                        .map_err(error)?
                        .execute(params![
                            key.session_id,
                            key.branch_id,
                            sequence,
                            snapshot.interpreter,
                            uuid_id,
                            event_id,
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
            let v62 = self.db.format >= super::sqlite::FORMAT_BEFORE_CONTENT_COMPRESSION;
            self.db
                .run_read(move |connection| {
                    if v62 {
                        let row: Option<(u64, i64, Vec<u8>, String, String)> = connection
                            .query_row(
                                "SELECT s.sequence, s.uuid_id, s.event_id, s.interpreter, s.state \
                                 FROM timeline_snapshots s \
                                 JOIN timeline_events e \
                                   ON e.session_id=s.session_id AND e.branch_id=s.branch_id \
                                  AND e.sequence=s.sequence \
                                  AND e.uuid_id=s.uuid_id AND e.event_id=s.event_id \
                                 WHERE s.session_id=?1 AND s.branch_id=?2 AND s.sequence<=?3 AND s.interpreter=?4 \
                                   AND typeof(s.sequence)='integer' AND s.sequence>0 \
                                   AND typeof(s.uuid_id)='integer' AND s.uuid_id IN (0, 1) \
                                   AND typeof(s.event_id)='blob' AND typeof(s.state)='text' \
                                 ORDER BY s.sequence DESC LIMIT 1",
                                params![
                                    key.session_id,
                                    key.branch_id,
                                    sql_sequence(through)?,
                                    interpreter
                                ],
                                |row| {
                                    Ok((
                                        read_sequence(row, 0)?,
                                        row.get(1)?,
                                        row.get(2)?,
                                        row.get(3)?,
                                        row.get(4)?,
                                    ))
                                },
                            )
                            .optional()
                            .map_err(error)?;
                        row.map(|(sequence, uuid_id, bytes, interpreter, state)| {
                            Ok(RecoverySnapshot {
                                sequence,
                                event_id: super::compact::decode_event_id(uuid_id, &bytes)?,
                                interpreter,
                                state,
                            })
                        })
                        .transpose()
                    } else {
                        connection
                            .query_row(
                                "SELECT s.sequence, s.event_id, s.interpreter, s.state FROM timeline_snapshots s JOIN timeline_events e ON e.session_id=s.session_id AND e.branch_id=s.branch_id AND e.sequence=s.sequence AND e.event_id=s.event_id WHERE s.session_id=?1 AND s.branch_id=?2 AND s.sequence<=?3 AND s.interpreter=?4 AND typeof(s.sequence)='integer' AND s.sequence>0 AND typeof(s.event_id)='text' AND typeof(s.state)='text' ORDER BY s.sequence DESC LIMIT 1",
                                params![
                                    key.session_id,
                                    key.branch_id,
                                    sql_sequence(through)?,
                                    interpreter
                                ],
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
                    }
                })
                .await
        })
    }
    fn set_branch_title<'a>(
        &'a self,
        key: &'a TimelineKey,
        title: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            dim_agent_runtime::validate_branch_title_update(&key.branch_id, title)?;
            let key = key.clone();
            let title = title.to_owned();
            self.db
                .run(move |connection| {
                    let tx = connection
                        .transaction_with_behavior(TransactionBehavior::Immediate)
                        .map_err(error)?;
                    let raw: Option<String> = tx
                        .prepare_cached(
                            "SELECT info FROM timeline_branches WHERE session_id = ?1 AND branch_id = ?2",
                        )
                        .map_err(error)?
                        .query_row(params![key.session_id, key.branch_id], |row| row.get(0))
                        .optional()
                        .map_err(error)?;
                    let Some(raw) = raw else {
                        return Err(AgentError::UnknownBranch(key.branch_id));
                    };
                    let mut info: BranchRecord = serde_json::from_str(&raw).map_err(error)?;
                    if info.id != key.branch_id {
                        return Err(error("branch directory identity mismatch"));
                    }
                    info.title = Some(title);
                    let encoded = serde_json::to_string(&info).map_err(error)?;
                    tx.prepare_cached(
                        "UPDATE timeline_branches SET info = ?3 WHERE session_id = ?1 AND branch_id = ?2",
                    )
                    .map_err(error)?
                    .execute(params![key.session_id, key.branch_id, encoded])
                    .map_err(error)?;
                    tx.commit().map_err(error)?;
                    Ok(())
                })
                .await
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

pub(crate) async fn fork_branch_session(
    store: &SessionStore,
    source: &str,
    fork: &str,
    segments: &[(String, u64)],
    facts: &super::fork_chain::ForkFacts,
    config: &str,
) -> Result<()> {
    dim_agent_runtime::check_session_id(source)?;
    dim_agent_runtime::check_session_id(fork)?;
    dim_agent_runtime::check_new_session_id(fork)?;
    let ownership = store.ownership.lock().await;
    if let Some(cwd) = config_cwd(config) {
        store.reject_deletion(&cwd, &ownership).await?;
    }
    match &store.backend {
        SessionBackend::Sqlite(t) => {
            t.fork_branch_session(source, fork, segments, facts, config)
                .await
        }
        SessionBackend::Postgres(t) => {
            t.db.fork_branch_session(source, fork, segments, facts, config)
                .await
        }
    }
}
