use crate::{catalog::Catalog, store::Document};
use dim_agent_capabilities::host::StoredSessionFile;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, RwLock},
};
use tokio::sync::{OwnedMutexGuard, OwnedSemaphorePermit, Semaphore};

pub(crate) const MAX_DELIVERIES_IN_FLIGHT: usize = 8;

pub struct InstanceState {
    catalog: Arc<Catalog>,
    subscriptions: RwLock<Document>,
    change: tokio::sync::Mutex<()>,
    sessions: KeyedLocks,
    events: KeyedLocks,
    budget: Arc<Semaphore>,
    admission_ctx: Mutex<Option<rutis::Ctx>>,
}

impl Default for InstanceState {
    fn default() -> Self {
        Self {
            catalog: Arc::new(Catalog::default()),
            subscriptions: RwLock::new(Document::default()),
            change: tokio::sync::Mutex::new(()),
            sessions: KeyedLocks::default(),
            events: KeyedLocks::default(),
            budget: Arc::new(Semaphore::new(MAX_DELIVERIES_IN_FLIGHT)),
            admission_ctx: Mutex::new(None),
        }
    }
}

impl InstanceState {
    pub(crate) fn set_admission_ctx(&self, ctx: rutis::Ctx) {
        *self.admission_ctx.lock().expect("eventhub admission ctx") = Some(ctx);
    }

    pub(crate) fn clear_admission_ctx(&self) {
        *self.admission_ctx.lock().expect("eventhub admission ctx") = None;
    }

    pub(crate) fn admission_ctx(&self, fallback: &rutis::Ctx) -> rutis::Ctx {
        self.admission_ctx
            .lock()
            .expect("eventhub admission ctx")
            .clone()
            .unwrap_or_else(|| fallback.clone())
    }
    pub(crate) fn catalog(&self) -> &Arc<Catalog> {
        &self.catalog
    }

    pub(crate) fn subscriptions(&self) -> Document {
        self.subscriptions
            .read()
            .expect("the subscription set")
            .clone()
    }

    pub(crate) fn replace_subscriptions(&self, document: Document) {
        *self.subscriptions.write().expect("the subscription set") = document;
    }

    pub(crate) async fn change_lock(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.change.lock().await
    }

    pub(crate) async fn session_lock(&self, session_id: &str) -> KeyedLock {
        self.sessions.lock(session_id).await
    }

    pub(crate) async fn event_lock(&self, submission_id: &str) -> KeyedLock {
        self.events.lock(submission_id).await
    }

    pub(crate) async fn delivery_permit(&self) -> OwnedSemaphorePermit {
        self.budget
            .clone()
            .acquire_owned()
            .await
            .expect("the install's delivery budget is never closed")
    }
}

#[derive(Default)]
pub(crate) struct KeyedLocks {
    inner: Arc<KeyedLocksInner>,
}

#[derive(Default)]
struct KeyedLocksInner {
    locks: Mutex<HashMap<String, Arc<LockEntry>>>,
}

struct LockEntry {
    lock: Arc<tokio::sync::Mutex<()>>,
    files: Mutex<HashMap<String, StoredSessionFile>>,
}

impl KeyedLocks {
    async fn lock(&self, key: &str) -> KeyedLock {
        let entry = {
            let mut locks = self.inner.locks.lock().expect("the lock map");
            locks
                .entry(key.to_owned())
                .or_insert_with(|| {
                    Arc::new(LockEntry {
                        lock: Arc::new(tokio::sync::Mutex::new(())),
                        files: Mutex::new(HashMap::new()),
                    })
                })
                .clone()
        };
        let guard = entry.lock.clone().lock_owned().await;
        KeyedLock {
            inner: self.inner.clone(),
            key: key.to_owned(),
            entry: Some(entry),
            guard: Some(guard),
        }
    }
}

pub(crate) struct KeyedLock {
    inner: Arc<KeyedLocksInner>,
    key: String,
    entry: Option<Arc<LockEntry>>,
    guard: Option<OwnedMutexGuard<()>>,
}

impl KeyedLock {
    pub(crate) fn files(&self) -> MutexGuard<'_, HashMap<String, StoredSessionFile>> {
        self.entry
            .as_ref()
            .expect("a keyed lock holds its entry until it drops")
            .files
            .lock()
            .expect("the entry's files")
    }
}

impl Drop for KeyedLock {
    fn drop(&mut self) {
        self.guard.take();
        let entry = self
            .entry
            .take()
            .expect("a keyed lock holds its entry until it drops");
        let mut locks = self.inner.locks.lock().expect("the lock map");
        if Arc::strong_count(&entry) == 2 {
            locks.remove(&self.key);
        }
    }
}
