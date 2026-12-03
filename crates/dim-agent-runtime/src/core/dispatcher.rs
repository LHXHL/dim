use super::keys::KeyFilter;
use crate::{AgentError, BoxFuture, Result, Timeline, panic_message};
use dim_agent_types::AgentEvent;
use futures_util::FutureExt;
use rutis::host::{ErrorKind, InstanceId};
use rutis::service;
use rutis::{Ctx, Error, Event};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::Arc,
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// The committed timeline event delivered through the rutis event bus, under
/// its branch's private name ([`committed_name`]).
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct Committed {
    /// The name it is dispatched under, not part of the value.
    #[serde(skip)]
    name: String,
    event: Arc<AgentEvent>,
}
impl Event for Committed {
    const NAME: &'static str = "";
    type Value = ();
    fn name(&self) -> &str {
        &self.name
    }
}

/// The branch's private channel. The bus is flat, so the name carries the
/// branch instance; only the Dispatcher builds it.
fn committed_name(instance: InstanceId) -> String {
    format!("dim/timeline/{instance}/committed")
}

type Handler = dyn Fn(Arc<AgentEvent>) -> BoxFuture<'static, Result<()>> + Send + Sync;
/// A listener another language hands over: it receives the committed event the
/// timeline wrote and reports its own failure.
pub type Listener = Arc<
    dyn Fn(Arc<AgentEvent>) -> BoxFuture<'static, std::result::Result<(), Error>> + Send + Sync,
>;

/// Forwards committed events to one subscriber: unmatched keys are skipped,
/// handler errors become an explicit dispatcher failure, and handler panics
/// are attributed to the subscriber before the defect stops the branch.
struct SubscriptionListener {
    name: String,
    keys: KeyFilter,
    handler: Arc<Handler>,
    progress: DispatchProgress,
}
impl SubscriptionListener {
    async fn on_event(
        &self,
        ctx: &Ctx,
        event: &Committed,
    ) -> std::result::Result<Option<()>, Error> {
        if !self.keys.matches(event.event.kind.key()) {
            return Ok(None);
        }
        let (name, failures) = (&self.name, &self.progress);
        let cancelled = ctx.cancelled();
        let future = match catch_unwind(AssertUnwindSafe(|| (self.handler)(event.event.clone()))) {
            Ok(future) => future,
            Err(panic) => return Err(self::panic(failures, name, panic)),
        };
        tokio::select! {
            _ = cancelled => {}
            result = AssertUnwindSafe(future).catch_unwind() => match result {
                Ok(Ok(())) => {}
                Ok(Err(error)) => failures.fail(error),
                Err(panic) => return Err(self::panic(failures, name, panic)),
            },
        }
        Ok(None)
    }
}

/// Records an attributed fault and returns the defect that stops dispatch.
fn panic(failures: &DispatchProgress, name: &str, payload: Box<dyn std::any::Any + Send>) -> Error {
    failures.fail(AgentError::fault(name, panic_message(payload)));
    rutis::Error::from(ErrorKind::PluginFailed(
        format!("{name} handler panicked").into(),
    ))
}

/// The facts a rebuilding consumer holds while its read runs, and the cutoff
/// the read took: facts at or below it were folded already.
struct Held {
    holding: bool,
    covered: u64,
    events: Vec<Arc<AgentEvent>>,
}

#[derive(Clone, Debug, Default)]
pub struct DispatchState {
    pub sequence: u64,
    pub failure: Option<AgentError>,
}

/// How far one line's dispatch reached and the failure that stopped it, as a
/// read answers it in any language.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DispatchSnapshot {
    pub sequence: u64,
    pub failure: Option<crate::SessionFault>,
}

/// One branch's dispatch progress: how far dispatch reached and the failure
/// that stopped it. Owner state the [`Dispatcher`] advances and the branch's
/// runtime reads, so it is not a service: a receiver and an error are not data.
#[derive(Clone, Debug, Default)]
pub(crate) struct DispatchProgress {
    state: Arc<watch::Sender<DispatchState>>,
}

impl DispatchProgress {
    pub(crate) fn new(sequence: u64) -> Self {
        Self {
            state: Arc::new(
                watch::channel(DispatchState {
                    sequence,
                    failure: None,
                })
                .0,
            ),
        }
    }

    /// Records the failure that stopped dispatch. The first one wins.
    pub(crate) fn fail(&self, error: AgentError) {
        self.state.send_modify(|s| {
            if s.failure.is_none() {
                s.failure = Some(error);
            }
        });
    }

    pub(crate) fn failure(&self) -> Option<AgentError> {
        self.state.borrow().failure.clone()
    }

    pub(crate) fn sequence(&self) -> u64 {
        self.state.borrow().sequence
    }

    pub(crate) fn watch(&self) -> watch::Receiver<DispatchState> {
        self.state.subscribe()
    }

    pub(crate) fn snapshot(&self) -> DispatchSnapshot {
        let state = self.state.borrow();
        DispatchSnapshot {
            sequence: state.sequence,
            failure: state.failure.clone().map(Into::into),
        }
    }

    pub(crate) fn notify(&self) {
        self.state.send_modify(|_| {});
    }
}

/// Delivers one branch's committed events on that branch's private channel.
#[derive(Clone)]
pub struct Dispatcher {
    progress: DispatchProgress,
    instance: InstanceId,
    timeline: Timeline,
}
#[service]
impl Dispatcher {
    pub(crate) fn new(
        progress: DispatchProgress,
        instance: InstanceId,
        timeline: Timeline,
    ) -> Self {
        Self {
            progress,
            instance,
            timeline,
        }
    }
    /// Registers an ordered consumer that rebuilds: the subscribe and rebuild
    /// steps of the capability reload protocol as one registration (plugin
    /// contract §5.2). It subscribes like [`Self::subscribe`] and holds the
    /// facts that match the keys, calls `rebuild` once, which reads the facts
    /// the part folds through this branch's `timeline` and returns the cutoff
    /// that read took, then delivers the held facts and every later matching
    /// fact above that cutoff, in sequence order and none twice. Live facts
    /// wait until `rebuild` returns, so work it leaves to do, such as terminals
    /// for open operations, is done before them. A `rebuild` failure is
    /// returned and lets no live fact through; live failures and the lifetime
    /// are [`Self::subscribe`]'s.
    pub async fn consume(
        &self,
        ctx: &Ctx,
        name: String,
        keys: Vec<String>,
        rebuild: Arc<dyn Fn() -> BoxFuture<'static, Result<u64>> + Send + Sync>,
        handler: Arc<dyn Fn(AgentEvent) -> BoxFuture<'static, Result<()>> + Send + Sync>,
    ) -> Result<()> {
        let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
        let handler: Arc<Handler> = Arc::new(move |event: Arc<AgentEvent>| {
            let handler = handler.clone();
            Box::pin(async move { handler((*event).clone()).await })
        });
        let held = Arc::new(std::sync::Mutex::new(Held {
            holding: true,
            covered: 0,
            events: Vec::new(),
        }));
        let live = handler.clone();
        let staging = held.clone();
        self.subscribe(ctx, name, &keys, move |event| {
            let live = live.clone();
            let staging = staging.clone();
            Box::pin(async move {
                {
                    let mut held = staging.lock().unwrap();
                    if held.holding {
                        held.events.push(event);
                        return Ok(());
                    }
                    if event.sequence <= held.covered {
                        return Ok(());
                    }
                }
                live(event).await
            })
        })?;
        let through = rebuild().await?;
        held.lock().unwrap().covered = through;
        loop {
            let batch = {
                let mut held = held.lock().unwrap();
                if held.events.is_empty() {
                    held.holding = false;
                    break;
                }
                std::mem::take(&mut held.events)
            };
            for event in batch {
                if event.sequence > through {
                    handler(event).await?;
                }
            }
        }
        Ok(())
    }
    /// [`Self::subscribe`] in data form, for parts in other languages: the
    /// calling row's `ctx`, owned keys, and a handler taking the committed
    /// event by value whose failure is the subscriber's handler failure.
    pub fn listen(
        &self,
        ctx: &Ctx,
        name: String,
        keys: Vec<String>,
        handler: Listener,
    ) -> Result<()> {
        let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
        self.subscribe(ctx, name, &keys, move |event| {
            let handler = handler.clone();
            Box::pin(async move { handler(event).await.map_err(AgentError::from) })
        })
    }
    /// Last sequence assigned on this branch, published or not: the end a
    /// rebuild's read reaches, and the position live delivery continues from.
    pub fn committed(&self) -> u64 {
        self.timeline.committed()
    }
    pub fn sequence(&self) -> u64 {
        self.progress.sequence()
    }
    /// Records the failure that stopped dispatch: a part reports through this
    /// operation in any language, and the first report wins.
    pub fn fail(&self, fault: crate::SessionFault) {
        self.progress.fail(fault.into());
    }
    /// Wakes every observer of this line's dispatch progress.
    pub fn notify(&self) {
        self.progress.notify();
    }
    /// How far dispatch reached and the failure that stopped it.
    pub fn dispatch(&self) -> DispatchSnapshot {
        self.progress.snapshot()
    }
    /// Waits until dispatch reached `sequence`: every fact up to it is
    /// delivered. It answers the failure that stopped dispatch, and `Closed`
    /// once the branch's dispatch is gone.
    pub async fn reached(&self, sequence: u64) -> std::result::Result<(), crate::SessionFault> {
        let mut state = self.progress.watch();
        loop {
            {
                let current = state.borrow_and_update();
                if let Some(failure) = &current.failure {
                    return Err(failure.clone().into());
                }
                if current.sequence >= sequence {
                    return Ok(());
                }
            }
            if state.changed().await.is_err() {
                return Err(crate::AgentError::Closed("branch dispatch".into()).into());
            }
        }
    }
    pub(crate) async fn run(&self, timeline: Timeline, ctx: Ctx, stop: CancellationToken) {
        let mut reader = timeline.read(timeline.restored_sequence());
        let mut changed = self.progress.watch();
        loop {
            if self.progress.failure().is_some() {
                return;
            }
            let event = tokio::select! {
                _ = stop.cancelled() => return,
                _ = changed.changed() => continue,
                value = reader.next() => match value {
                    Ok(Some(event)) => event,
                    Ok(None) => return,
                    Err(error) => {
                        self.progress.fail(error);
                        return;
                    }
                },
            };
            let committed = Committed {
                name: committed_name(self.instance),
                event: event.clone(),
            };
            if let Err(error) = ctx.serial(committed).await {
                self.progress.fail(AgentError::from(error));
                return;
            }
            timeline.dispatched(event.sequence);
            self.progress
                .state
                .send_modify(|s| s.sequence = event.sequence);
        }
    }
}

impl Dispatcher {
    /// Registers a bus listener under `name` for the given event keys: exact
    /// keys, `"*"` for every key, or `"domain/*"` for every key in a domain.
    ///
    /// Handler errors are infrastructure failures: they surface as an
    /// explicit dispatcher failure instead of propagating through dispatch.
    /// Business outcomes are written to the Timeline by the handler itself.
    /// Handler panics are attributed to `name` and stop the branch.
    ///
    /// The listener lives on the branch's private channel and is removed
    /// with the registering plugin.
    fn subscribe(
        &self,
        ctx: &Ctx,
        name: impl Into<String>,
        keys: &[&str],
        handler: impl Fn(Arc<AgentEvent>) -> BoxFuture<'static, Result<()>> + Send + Sync + 'static,
    ) -> Result<()> {
        let keys = KeyFilter::new(keys)?;
        let handler: Arc<Handler> = Arc::new(handler);
        let listener = Arc::new(SubscriptionListener {
            name: name.into(),
            keys,
            handler,
            progress: self.progress.clone(),
        });
        ctx.listen::<Committed>()
            .name(committed_name(self.instance))
            .on(move |event, call| {
                let listener = listener.clone();
                async move { listener.on_event(call.ctx(), &event).await }
            })
            .map_err(AgentError::from)?;
        Ok(())
    }
}
