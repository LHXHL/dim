use super::{PostgresStorage, append_batch, db_error};
use dim_agent_runtime::{AgentError, PublishCallback, Result, StoredEvent, TimelineKey};
use dim_agent_types::EventKind;
use std::{
    collections::BTreeMap,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot, watch},
    time::Instant,
};

struct Batch {
    key: TimelineKey,
    events: Vec<StoredEvent>,
    publish: Option<PublishCallback>,
}
impl Batch {
    fn finish(&mut self, result: Result<()>) {
        if let Some(callback) = self.publish.take()
            && catch_unwind(AssertUnwindSafe(|| callback(result))).is_err()
        {
            tracing::error!("PostgreSQL Timeline publication callback panicked");
        }
    }
    fn streaming(&self) -> bool {
        self.events
            .iter()
            .all(|r| matches!(r.event.kind, EventKind::Text(_) | EventKind::Thinking(_)))
    }
}
impl Drop for Batch {
    fn drop(&mut self) {
        if self.publish.is_some() {
            self.finish(Err(stopped()));
        }
    }
}
fn stopped() -> AgentError {
    AgentError::Storage("PostgreSQL Timeline writer stopped".into())
}
enum Command {
    Append(Batch),
    Release(String, oneshot::Sender<()>),
}
type Failures = Arc<Mutex<BTreeMap<String, AgentError>>>;
pub(super) struct Writer {
    input: Mutex<Option<mpsc::UnboundedSender<Command>>>,
    stopped: watch::Receiver<bool>,
    failures: Failures,
}
impl Writer {
    pub fn start(db: Arc<PostgresStorage>) -> Self {
        let (send, receive) = mpsc::unbounded_channel();
        let (done, stopped) = watch::channel(false);
        let failures = Failures::default();
        let writer_failures = failures.clone();
        tokio::spawn(async move {
            run(db, receive, writer_failures).await;
            done.send_replace(true);
        });
        Self {
            input: Mutex::new(Some(send)),
            stopped,
            failures,
        }
    }
    pub fn append(
        &self,
        key: TimelineKey,
        events: Vec<StoredEvent>,
        publish: PublishCallback,
    ) -> Result<()> {
        let input = self.input.lock().unwrap();
        let sender = input.as_ref().ok_or_else(stopped)?;
        if let Some(failure) = self.failures.lock().unwrap().get(&key.session_id) {
            return Err(failure.clone());
        }
        sender
            .send(Command::Append(Batch {
                key,
                events,
                publish: Some(publish),
            }))
            .map_err(|e| {
                if let Command::Append(mut batch) = e.0 {
                    batch.publish.take();
                }
                stopped()
            })
    }
    pub async fn release(&self, session: &str) -> Result<()> {
        let (done, wait) = oneshot::channel();
        if let Some(sender) = self.input.lock().unwrap().as_ref() {
            let _ = sender.send(Command::Release(session.into(), done));
        } else {
            return Ok(());
        }
        let _ = wait.await;
        Ok(())
    }
    pub async fn shutdown(&self) -> Result<()> {
        self.input.lock().unwrap().take();
        self.stopped
            .clone()
            .wait_for(|done| *done)
            .await
            .map_err(|_| stopped())?;
        Ok(())
    }
}
async fn run(
    db: Arc<PostgresStorage>,
    mut input: mpsc::UnboundedReceiver<Command>,
    failures: Failures,
) {
    let window = db
        .round_trip
        .clamp(Duration::from_millis(1), Duration::from_millis(20));
    let mut previous = Instant::now() - window;
    let mut deferred = None;
    loop {
        let command = match deferred.take() {
            Some(command) => command,
            None => match input.recv().await {
                Some(cmd) => cmd,
                None => break,
            },
        };
        let first = match command {
            Command::Append(batch) => batch,
            Command::Release(id, done) => {
                failures.lock().unwrap().remove(&id);
                let _ = done.send(());
                continue;
            }
        };
        let mut streaming = first.streaming();
        let mut batches = vec![first];
        loop {
            let next = match input.try_recv() {
                Ok(command) => Some(command),
                Err(mpsc::error::TryRecvError::Empty)
                    if streaming && Instant::now() < previous + window =>
                {
                    tokio::time::timeout_at(previous + window, input.recv())
                        .await
                        .ok()
                        .flatten()
                }
                Err(_) => None,
            };
            match next {
                Some(Command::Append(batch)) => {
                    streaming &= batch.streaming();
                    batches.push(batch);
                }
                other => {
                    deferred = other;
                    break;
                }
            }
        }
        previous = Instant::now();
        commit(&db, &mut batches, &failures).await;
    }
}
async fn write(db: &PostgresStorage, batches: &[(&TimelineKey, &[StoredEvent])]) -> Result<()> {
    let mut client = db.client().await?;
    let tx = client.transaction().await.map_err(db_error)?;
    for (key, events) in batches {
        append_batch(&tx, key, events).await?;
    }
    tx.commit().await.map_err(db_error)
}
async fn commit(db: &PostgresStorage, batches: &mut [Batch], failures: &Failures) {
    let mut outcomes = BTreeMap::new();
    let mut active = Vec::new();
    {
        let failed = failures.lock().unwrap();
        for batch in batches.iter() {
            if let Some(error) = failed.get(&batch.key.session_id) {
                outcomes.insert(batch.key.session_id.clone(), error.clone());
            } else {
                active.push((&batch.key, batch.events.as_slice()));
            }
        }
    }
    if !active.is_empty() && write(db, &active).await.is_err() {
        // A disconnect may hide a successful COMMIT. On a new transaction the
        // writer locks each head and compares already-committed ranges before replay.
        let mut sessions = BTreeMap::<_, Vec<_>>::new();
        for batch in active {
            sessions.entry(&batch.0.session_id).or_default().push(batch);
        }
        for (id, session) in sessions {
            if let Err(error) = write(db, &session).await {
                outcomes.insert(id.clone(), error.clone());
                failures.lock().unwrap().insert(id.clone(), error);
            }
        }
    }
    for batch in batches {
        batch.finish(
            outcomes
                .get(&batch.key.session_id)
                .cloned()
                .map_or(Ok(()), Err),
        );
    }
}
