use crate::{
    document::{Job, SCHEDULE_SOURCE, ScheduleDocument, canonical_instant},
    loops::{self, Loop},
    methods::Shared,
    runs::{self, Delivery, SchedulerError as Error},
};
use dim_agent_capabilities::{
    file_storage::{plugin_files::PluginFiles, plugin_records::*},
    settings::{Settings, SettingsScope, read_private},
};
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

const STORE: &str = "scheduler";
const ATTEMPTS: usize = 6;
const OVERLAP: SignedDuration = SignedDuration::from_secs(300);

#[derive(Clone, Default, PartialEq)]
pub(crate) struct State {
    pub document: ScheduleDocument,
    pub runs: Vec<Delivery>,
    pub loops: Vec<Loop>,
    pub windows: HashMap<String, String>,
    pub pending_deletions: HashSet<String>,
    claims: HashMap<String, Claim>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Claim {
    id: String,
    at: String,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct StoredLoop<T, C> {
    record: T,
    claim: Option<C>,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Config<T> {
    max_concurrent_runs: u32,
    order: Vec<T>,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Window<T> {
    job: T,
    at: T,
}

#[derive(Serialize, PartialEq)]
#[serde(untagged)]
enum Row<'a> {
    Config(Config<&'a str>),
    Job(&'a Job),
    Loop(StoredLoop<&'a Loop, &'a Claim>),
    Run(&'a Delivery),
    Window(Window<&'a str>),
    Delete(&'a str),
}

fn invalid(error: impl std::fmt::Display) -> Error {
    Error::invalid_data(error.to_string())
}

fn decode<T: DeserializeOwned>(row: &PluginRecord) -> Result<T, Error> {
    serde_json::from_str(&row.body)
        .map_err(|err| invalid(format!("scheduler record {}: {err}", row.key)))
}

impl State {
    fn rows(&self) -> HashMap<String, Row<'_>> {
        let mut rows = HashMap::new();
        rows.insert(
            "config".into(),
            Row::Config(Config {
                max_concurrent_runs: self.document.max_concurrent_runs,
                order: self
                    .document
                    .jobs
                    .iter()
                    .map(|job| job.id.as_str())
                    .collect(),
            }),
        );
        for job in &self.document.jobs {
            rows.insert(record_key("job", &job.id), Row::Job(job));
        }
        for run in &self.runs {
            rows.insert(record_key("run", &run.run_id), Row::Run(run));
        }
        for record in &self.loops {
            rows.insert(
                record_key("loop", &record.loop_id),
                Row::Loop(StoredLoop {
                    record,
                    claim: self.claims.get(&record.loop_id),
                }),
            );
        }
        for id in &self.pending_deletions {
            rows.insert(record_key("delete", id), Row::Delete(id));
        }
        for (job, at) in &self.windows {
            rows.insert(record_key("window", job), Row::Window(Window { job, at }));
        }
        rows
    }

    fn changes(&self, before: Option<&Self>) -> Result<Vec<RecordChange>, Error> {
        let mut old = before.map(Self::rows).unwrap_or_default();
        let mut changes = Vec::new();
        for (key, row) in self.rows() {
            let previous = old.remove(&key);
            if previous.as_ref() == Some(&row) {
                continue;
            }
            let body = serde_json::to_string(&row).map_err(invalid)?;
            changes.push(if previous.is_some() {
                RecordChange::Replace { key, body }
            } else {
                RecordChange::Insert { key, body }
            });
        }
        changes.extend(old.into_keys().map(|key| RecordChange::Delete { key }));
        Ok(changes)
    }

    fn load(records: Vec<PluginRecord>) -> Result<Self, Error> {
        let mut state = Self::default();
        let mut config = None;
        for row in records {
            let kind = row.key.split(['/', '#']).next().unwrap();
            match kind {
                "config" if row.key == "config" => config = Some(decode::<Config<String>>(&row)?),
                "job" => {
                    let job: Job = decode(&row)?;
                    if record_key(kind, &job.id) != row.key {
                        return Err(invalid("scheduler job ID mismatch"));
                    }
                    state.document.jobs.push(job);
                }
                "run" => {
                    let run: Delivery = decode(&row)?;
                    if record_key(kind, &run.run_id) != row.key {
                        return Err(invalid("scheduler run ID mismatch"));
                    }
                    run.validate().map_err(invalid)?;
                    state.runs.push(run);
                }
                "loop" => {
                    let StoredLoop { record, claim } = decode::<StoredLoop<Loop, Claim>>(&row)?;
                    if record_key(kind, &record.loop_id) != row.key {
                        return Err(invalid("scheduler loop ID mismatch"));
                    }
                    record.validate().map_err(invalid)?;
                    if let Some(claim) = claim {
                        if canonical_instant(&claim.at).is_none()
                            || record.delivering_round.is_none()
                        {
                            return Err(invalid("invalid loop claim"));
                        }
                        state.claims.insert(record.loop_id.clone(), claim);
                    }
                    state.loops.push(record);
                }
                "delete" => {
                    let id: String = decode(&row)?;
                    if id.is_empty() || record_key(kind, &id) != row.key {
                        return Err(invalid("invalid scheduler deletion"));
                    }
                    state.pending_deletions.insert(id);
                }
                "window" => {
                    let Window { job, at } = decode::<Window<String>>(&row)?;
                    if record_key(kind, &job) != row.key
                        || canonical_instant(&at).is_none()
                        || state.windows.insert(job, at).is_some()
                    {
                        return Err(invalid("invalid scheduler window"));
                    }
                }
                _ => return Err(invalid(format!("unrecognized scheduler key {}", row.key))),
            }
        }
        let config = config.ok_or_else(|| invalid("scheduler configuration is missing"))?;
        state.document.max_concurrent_runs = config.max_concurrent_runs;
        let order: HashMap<_, _> = config
            .order
            .into_iter()
            .enumerate()
            .map(|(i, id)| (id, i))
            .collect();
        state
            .document
            .jobs
            .sort_by_key(|job| order.get(&job.id).copied().unwrap_or(usize::MAX));
        state.document.update_version();
        state.document.validate().map_err(invalid)?;
        Ok(state)
    }

    pub fn foreign_loop_claim(&self, id: &str, store: &Store) -> Option<&str> {
        self.claims
            .get(id)
            .filter(|claim| store.shared && claim.id != store.owner)
            .map(|claim| claim.at.as_str())
    }
}
pub(crate) fn recent(text: &str, now: Timestamp) -> bool {
    canonical_instant(text).is_some_and(|at| now.duration_since(at) < OVERLAP)
}

pub(crate) struct Snapshot {
    revision: Revision,
    state: Arc<State>,
}

pub(crate) struct Store {
    api: Arc<PluginRecords>,
    pub shared: bool,
    owner: String,
    pub(crate) current: Mutex<Snapshot>,
    pub reloaded: AtomicBool,
    #[cfg(feature = "testing")]
    pub calls: std::sync::atomic::AtomicUsize,
    stop: CancellationToken,
    #[cfg(feature = "testing")]
    pub inject: std::sync::atomic::AtomicUsize,
    #[cfg(feature = "testing")]
    pub input_holds: std::sync::Mutex<std::collections::VecDeque<Arc<tokio::sync::Notify>>>,
}

async fn retry<T, F: Future<Output = Result<T, RecordError>> + Send>(
    stop: &CancellationToken,
    mut operation: impl FnMut() -> F,
) -> Result<T, RecordError> {
    for attempt in 0..ATTEMPTS {
        let outcome = tokio::select! {
            biased;
            _ = stop.cancelled() => return Err(RecordError::Cancelled),
            result = operation() => result,
        };
        match outcome {
            Err(RecordError::Busy) if attempt + 1 < ATTEMPTS => tokio::select! {
                _=stop.cancelled()=>return Err(RecordError::Cancelled),
                _=tokio::time::sleep(Duration::from_millis(20<<attempt))=>{}
            },
            result => return result,
        }
    }
    unreachable!()
}

fn storage(err: RecordError) -> Error {
    match err {
        RecordError::Conflict => Error::schedule_conflict(err.to_string()),
        RecordError::Cancelled => Error::cancelled(err.to_string()),
        RecordError::Corrupt | RecordError::Invalid => invalid(err),
        _ => Error::storage(err.to_string()),
    }
}

impl Store {
    pub async fn open(api: Arc<PluginRecords>, stop: CancellationToken) -> Result<Self, Error> {
        let page = retry(&stop, || async {
            api.read(ReadRecords {
                store: STORE.into(),
                limit: 0,
                at: None,
                after: None,
            })
            .await
        })
        .await
        .map_err(storage)?;
        let store = Self {
            api,
            shared: page.shared,
            owner: uuid::Uuid::new_v4().to_string(),
            current: Mutex::new(Snapshot {
                revision: page.revision,
                state: Arc::default(),
            }),
            reloaded: AtomicBool::new(false),
            #[cfg(feature = "testing")]
            calls: Default::default(),
            stop,
            #[cfg(feature = "testing")]
            inject: Default::default(),
            #[cfg(feature = "testing")]
            input_holds: Default::default(),
        };
        Ok(store)
    }

    pub async fn initialize(&self, settings: &Settings, files: &PluginFiles) -> Result<(), Error> {
        let loaded = self.current.lock().await.revision.0 != 0;
        if loaded {
            let snapshot = self.load().await?;
            *self.current.lock().await = snapshot;
        } else {
            let legacy = read_private(settings, SCHEDULE_SOURCE, SettingsScope::User, &self.stop)
                .await
                .map_err(invalid)?;
            let mut state = State {
                document: serde_json::from_value(legacy.document).map_err(invalid)?,
                runs: runs::read_legacy(files, &self.stop).await?,
                loops: loops::read_legacy(files, &self.stop).await?,
                ..Default::default()
            };
            state.document.validate().map_err(invalid)?;
            for run in &state.runs {
                if let Some(at) = canonical_instant(&run.window) {
                    let latest = state
                        .windows
                        .entry(run.job_id.clone())
                        .or_insert_with(|| run.window.clone());
                    if canonical_instant(latest) < Some(at) {
                        latest.clone_from(&run.window);
                    }
                }
            }
            if state != State::default() {
                let mut initial = Some(state);
                self.update(&self.stop, |current| {
                    let Some(import) = initial.take() else {
                        return Ok((false, ()));
                    };
                    *current = import;
                    Ok((true, ()))
                })
                .await?;
            }
        }
        Ok(())
    }

    async fn read(&self, request: ReadRecords) -> Result<RecordPage, RecordError> {
        #[cfg(feature = "testing")]
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.api.read(request).await
    }

    async fn load(&self) -> Result<Snapshot, Error> {
        'restart: for _ in 0..ATTEMPTS {
            let mut request = ReadRecords {
                store: STORE.into(),
                limit: 256,
                at: None,
                after: None,
            };
            let mut rows = Vec::new();
            loop {
                let page = match retry(&self.stop, || self.read(request.clone())).await {
                    Err(RecordError::Conflict) => continue 'restart,
                    result => result.map_err(storage)?,
                };
                rows.extend(page.records);
                if page.next.is_none() {
                    return Ok(Snapshot {
                        revision: page.revision,
                        state: Arc::new(if page.revision.0 == 0 {
                            State::default()
                        } else {
                            State::load(rows)?
                        }),
                    });
                }
                request.at = Some(page.revision);
                request.after = page.next;
            }
        }
        Err(Error::schedule_conflict("scheduler changed during read"))
    }

    pub async fn refresh(&self) -> Result<Arc<State>, Error> {
        tokio::time::timeout(Duration::from_secs(5), async {
            let page = retry(&self.stop, || async {
                self.read(ReadRecords {
                    store: STORE.into(),
                    limit: 0,
                    at: None,
                    after: None,
                })
                .await
            })
            .await
            .map_err(storage)?;
            let mut current = self.current.lock().await;
            if page.revision != current.revision {
                *current = self.load().await?;
                self.reloaded.store(true, Ordering::Release);
            }
            Ok(current.state.clone())
        })
        .await
        .map_err(|_| Error::storage("scheduler refresh timed out, retry later"))?
    }

    pub async fn state(&self) -> Arc<State> {
        self.current.lock().await.state.clone()
    }

    pub async fn update<T>(
        &self,
        cancel: &CancellationToken,
        mut change: impl FnMut(&mut State) -> Result<(bool, T), Error>,
    ) -> Result<T, Error> {
        let mut current = self.current.lock().await;
        for _ in 0..ATTEMPTS {
            if cancel.is_cancelled() {
                return Err(Error::cancelled("scheduler write cancelled"));
            }
            let mut next = (*current.state).clone();
            let (dirty, result) = change(&mut next)?;
            if !dirty {
                return Ok(result);
            }
            next.claims.retain(|id, _| {
                next.loops
                    .iter()
                    .any(|l| l.loop_id == *id && l.delivering_round.is_some())
            });
            let base = current.revision;
            let changes = next.changes((base.0 != 0).then_some(&current.state))?;
            if changes.is_empty() {
                return Ok(result);
            }
            let request = CommitRecords {
                store: STORE.into(),
                base,
                changes,
            };
            let committed = retry(&self.stop, || async {
                #[cfg(feature = "testing")]
                if self
                    .inject
                    .try_update(
                        std::sync::atomic::Ordering::Relaxed,
                        std::sync::atomic::Ordering::Relaxed,
                        |n| (n > 1).then(|| n - 1),
                    )
                    .is_ok()
                {
                    return Err(RecordError::Busy);
                }
                #[cfg(feature = "testing")]
                self.calls.fetch_add(1, Ordering::Relaxed);
                let outcome = self.api.commit(request.clone()).await;
                #[cfg(feature = "testing")]
                if outcome.is_ok() && self.inject.swap(0, std::sync::atomic::Ordering::Relaxed) == 1
                {
                    return Err(RecordError::CommitUnknown {
                        message: "lost commit response".into(),
                    });
                }
                outcome
            })
            .await;
            match committed {
                Ok(done) => {
                    *current = Snapshot {
                        revision: done.revision,
                        state: Arc::new(next),
                    }
                }
                Err(RecordError::Conflict) => {
                    *current = self.load().await?;
                    self.reloaded.store(true, Ordering::Release);
                    continue;
                }
                Err(error @ RecordError::CommitUnknown { .. }) => {
                    *current = self.load().await?;
                    self.reloaded.store(true, Ordering::Release);
                    let actual = current.state.rows();
                    let expected = next.rows();
                    if current.revision.0 <= base.0
                        || !request.changes.iter().all(|change| match change {
                            RecordChange::Delete { key } => !actual.contains_key(key),
                            RecordChange::Insert { key, .. }
                            | RecordChange::Replace { key, .. } => {
                                actual.get(key) == expected.get(key)
                            }
                        })
                    {
                        return Err(storage(error));
                    }
                }
                Err(error) => return Err(storage(error)),
            }
            return Ok(result);
        }
        Err(Error::schedule_conflict("concurrent scheduler updates"))
    }
}

impl Shared {
    pub async fn mark_loop(&self, record: &Loop) -> Result<bool, Error> {
        self.store
            .update(&self.stop, |state| {
                let Some(item) = state.loops.iter_mut().find(|l| l.loop_id == record.loop_id)
                else {
                    return Ok((false, false));
                };
                if item != record || item.delivering_round.is_some() {
                    return Ok((false, false));
                }
                item.delivering_round = Some(item.round);
                state.claims.insert(
                    item.loop_id.clone(),
                    Claim {
                        id: self.store.owner.clone(),
                        at: runs::stamp(self.now()),
                    },
                );
                Ok((true, true))
            })
            .await
    }

    pub fn defer_launch(&self, run: &Delivery) -> bool {
        self.store.shared
            && run.session_id.is_none()
            && recent(&run.created_at, self.now())
            && !self.owned.lock().unwrap().contains(&run.run_id)
    }
}
