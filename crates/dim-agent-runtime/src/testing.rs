use crate::assembly::{Factory, loader_error, row};
use crate::*;
use rutis::host::{BoxFuture as RutisFuture, CtxHost, DynPlugin, Effect, ErrorKind};
use rutis::{Ctx, Error};
use rutis_loader::Loader;
use serde_json::{Value, json};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

/// Registers a draft transform on a line's timeline; see [`crate::core::before`].
pub use crate::core::before as timeline_before;

pub struct MinimalHost {
    agent: Agent,
    root: Ctx,
    loader: Loader,
    rows: Value,
    closed: bool,
}

impl MinimalHost {
    pub async fn start(builder: &AgentBuilder) -> Result<Self> {
        Self::start_with(builder, |_, _| Ok(())).await
    }

    pub async fn start_with(
        builder: &AgentBuilder,
        prepare: impl FnOnce(&Ctx, &mut Modules) -> Result<()>,
    ) -> Result<Self> {
        let root = Ctx::root_with_sink(
            tokio::runtime::Handle::current(),
            Arc::new(|error| tracing::error!(%error, "Agent runtime error")),
        );
        match assemble(builder, &root, prepare).await {
            Ok((agent, loader, rows)) => Ok(Self {
                agent,
                root,
                loader,
                rows,
                closed: false,
            }),
            Err(error) => Err(match root.shutdown().await {
                Ok(()) => error,
                Err(cleanup) => error.with_cleanup(AgentError::from(cleanup)),
            }),
        }
    }

    pub fn agent(&self) -> &Agent {
        &self.agent
    }

    pub fn root(&self) -> &Ctx {
        &self.root
    }

    pub fn loader(&self) -> &Loader {
        &self.loader
    }

    pub async fn set_rows(&self, rows: Vec<Value>) -> Result<()> {
        let layers = [
            ("assembly", self.rows.clone()),
            ("host", json!([{ "insert": rows }])),
        ]
        .into_iter()
        .map(|(name, rows)| {
            serde_json::from_value(rows)
                .map(|rows| rutis_loader::Layer::new(name, rows))
                .map_err(|error| AgentError::Build(error.to_string()))
        })
        .collect::<Result<Vec<_>>>()?;
        let report = self
            .loader
            .reconcile(layers, None)
            .await
            .map_err(loader_error)?;
        if !report.failures.is_empty() || !report.issues.is_empty() {
            return Err(AgentError::Build(format!(
                "{:?} {:?}",
                report.failures, report.issues
            )));
        }
        Ok(())
    }

    pub async fn close(mut self) -> Result<()> {
        self.closed = true;
        let mut errors = vec![];
        errors.extend(self.agent.close().await.err());
        errors.extend(self.root.shutdown().await.err().map(AgentError::from));
        AgentError::aggregate(errors)
    }
}

impl std::ops::Deref for MinimalHost {
    type Target = Agent;
    fn deref(&self) -> &Agent {
        &self.agent
    }
}

impl Drop for MinimalHost {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        let (close, root) = (self.agent.close(), self.root.clone());
        self.root.handle().clone().spawn(async move {
            let _ = close.await;
            let _ = root.shutdown().await;
        });
    }
}

struct LifecycleHold {
    session: String,
    branch: String,
    arrived: mpsc::UnboundedSender<String>,
    release: Arc<(Mutex<bool>, Condvar)>,
}
static LIFECYCLES: Mutex<Vec<LifecycleHold>> = Mutex::new(Vec::new());

pub struct HeldLifecycle {
    session: String,
    branch: String,
    arrived: mpsc::UnboundedReceiver<String>,
    release: Arc<(Mutex<bool>, Condvar)>,
}
impl HeldLifecycle {
    pub async fn arrived(&mut self) -> String {
        self.arrived.recv().await.unwrap_or_default()
    }
    pub fn release(&self) {
        let (released, wake) = &*self.release;
        *released.lock().unwrap() = true;
        wake.notify_all();
    }
}
impl Drop for HeldLifecycle {
    fn drop(&mut self) {
        self.release();
        let (session, branch) = (
            std::mem::take(&mut self.session),
            std::mem::take(&mut self.branch),
        );
        LIFECYCLES
            .lock()
            .unwrap()
            .retain(|hold| hold.session != session || hold.branch != branch);
    }
}

pub fn hold_lifecycle(session_id: &str, branch: &str) -> HeldLifecycle {
    let (arrived, wait) = mpsc::unbounded_channel();
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    LIFECYCLES.lock().unwrap().push(LifecycleHold {
        session: session_id.to_owned(),
        branch: branch.to_owned(),
        arrived,
        release: release.clone(),
    });
    HeldLifecycle {
        session: session_id.to_owned(),
        branch: branch.to_owned(),
        arrived: wait,
        release,
    }
}

pub(crate) fn lifecycle(session_id: &str, branch: &str) {
    let (arrived, release) = {
        let mut holds = LIFECYCLES.lock().unwrap();
        let Some(index) = holds
            .iter()
            .position(|hold| hold.session == session_id && hold.branch == branch)
        else {
            return;
        };
        let hold = holds.remove(index);
        (hold.arrived, hold.release)
    };
    let _ = arrived.send(branch.to_owned());
    let (released, wake) = &*release;
    let mut released = released.lock().unwrap();
    while !*released {
        released = wake.wait(released).unwrap();
    }
}

struct CloseHold {
    session: String,
    branch: String,
    arrived: mpsc::UnboundedSender<()>,
    release: watch::Receiver<bool>,
}
static CLOSES: Mutex<Vec<CloseHold>> = Mutex::new(Vec::new());

pub struct HeldClose {
    session: String,
    branch: String,
    arrived: mpsc::UnboundedReceiver<()>,
    release: watch::Sender<bool>,
}
impl HeldClose {
    pub async fn arrived(&mut self) {
        let _ = self.arrived.recv().await;
    }
    pub fn release(&self) {
        self.release.send_replace(true);
    }
}
impl Drop for HeldClose {
    fn drop(&mut self) {
        self.release();
        let (session, branch) = (
            std::mem::take(&mut self.session),
            std::mem::take(&mut self.branch),
        );
        CLOSES
            .lock()
            .unwrap()
            .retain(|hold| hold.session != session || hold.branch != branch);
    }
}

pub fn hold_close(session_id: &str, branch: &str) -> HeldClose {
    let (arrived, wait) = mpsc::unbounded_channel();
    let (release, released) = watch::channel(false);
    CLOSES.lock().unwrap().push(CloseHold {
        session: session_id.to_owned(),
        branch: branch.to_owned(),
        arrived,
        release: released,
    });
    HeldClose {
        session: session_id.to_owned(),
        branch: branch.to_owned(),
        arrived: wait,
        release,
    }
}

pub(crate) async fn closing(session_id: &str, branch: &str) {
    let (arrived, mut release) = {
        let mut holds = CLOSES.lock().unwrap();
        let Some(index) = holds
            .iter()
            .position(|hold| hold.session == session_id && hold.branch == branch)
        else {
            return;
        };
        let hold = holds.remove(index);
        (hold.arrived, hold.release)
    };
    let _ = arrived.send(());
    while !*release.borrow_and_update() {
        if release.changed().await.is_err() {
            return;
        }
    }
}

struct WaitHold {
    session: String,
    branch: String,
    arrived: mpsc::UnboundedSender<()>,
    release: watch::Receiver<bool>,
}
static WAITS: Mutex<Vec<WaitHold>> = Mutex::new(Vec::new());

pub struct HeldWait {
    session: String,
    branch: String,
    arrived: mpsc::UnboundedReceiver<()>,
    release: watch::Sender<bool>,
}
impl HeldWait {
    pub async fn arrived(&mut self) {
        let _ = self.arrived.recv().await;
    }
    pub fn release(&self) {
        self.release.send_replace(true);
    }
}
impl Drop for HeldWait {
    fn drop(&mut self) {
        self.release();
        let (session, branch) = (
            std::mem::take(&mut self.session),
            std::mem::take(&mut self.branch),
        );
        WAITS
            .lock()
            .unwrap()
            .retain(|hold| hold.session != session || hold.branch != branch);
    }
}

pub fn hold_dispatch_wait(session_id: &str, branch: &str) -> HeldWait {
    let (arrived, wait) = mpsc::unbounded_channel();
    let (release, released) = watch::channel(false);
    WAITS.lock().unwrap().push(WaitHold {
        session: session_id.to_owned(),
        branch: branch.to_owned(),
        arrived,
        release: released,
    });
    HeldWait {
        session: session_id.to_owned(),
        branch: branch.to_owned(),
        arrived: wait,
        release,
    }
}

pub(crate) async fn dispatch_wait(session_id: &str, branch: &str) {
    let (arrived, mut release) = {
        let mut holds = WAITS.lock().unwrap();
        let Some(index) = holds
            .iter()
            .position(|hold| hold.session == session_id && hold.branch == branch)
        else {
            return;
        };
        let hold = holds.remove(index);
        (hold.arrived, hold.release)
    };
    let _ = arrived.send(());
    while !*release.borrow_and_update() {
        if release.changed().await.is_err() {
            return;
        }
    }
}

struct PublicationHold {
    session: String,
    arrived: mpsc::UnboundedSender<()>,
    release: watch::Receiver<bool>,
}
static PUBLICATIONS: Mutex<Vec<PublicationHold>> = Mutex::new(Vec::new());

pub struct HeldPublication {
    session: String,
    arrived: mpsc::UnboundedReceiver<()>,
    release: watch::Sender<bool>,
}
impl HeldPublication {
    pub async fn arrived(&mut self) {
        let _ = self.arrived.recv().await;
    }
    pub fn release(&self) {
        self.release.send_replace(true);
    }
}
impl Drop for HeldPublication {
    fn drop(&mut self) {
        self.release();
        let session = std::mem::take(&mut self.session);
        PUBLICATIONS
            .lock()
            .unwrap()
            .retain(|hold| hold.session != session);
    }
}

pub fn hold_publication(session_id: &str) -> HeldPublication {
    let (arrived, wait) = mpsc::unbounded_channel();
    let (release, released) = watch::channel(false);
    PUBLICATIONS.lock().unwrap().push(PublicationHold {
        session: session_id.to_owned(),
        arrived,
        release: released,
    });
    HeldPublication {
        session: session_id.to_owned(),
        arrived: wait,
        release,
    }
}

pub(crate) async fn publishing(session_id: &str) {
    let (arrived, mut release) = {
        let mut holds = PUBLICATIONS.lock().unwrap();
        let Some(index) = holds.iter().position(|hold| hold.session == session_id) else {
            return;
        };
        let hold = holds.remove(index);
        (hold.arrived, hold.release)
    };
    let _ = arrived.send(());
    while !*release.borrow_and_update() {
        if release.changed().await.is_err() {
            return;
        }
    }
}

async fn assemble(
    builder: &AgentBuilder,
    root: &Ctx,
    prepare: impl FnOnce(&Ctx, &mut Modules) -> Result<()>,
) -> Result<(Agent, Loader, Value)> {
    let builder = builder.with_own_registry();
    let mut builtins = Modules::new();
    builtins.register("AgentAnchor", |build| {
        let slot = build.value::<AnchorSlot>().ok_or_else(|| {
            rutis::Error::from(ErrorKind::PluginFailed(
                "Agent created without its slot".into(),
            ))
        })?;
        Factory::new(move || Box::new(AgentAnchor((*slot).clone())) as Box<dyn DynPlugin>)
    });
    prepare(root, &mut builtins)?;
    let mut rows = builder.plugin_rows(&mut builtins).await?.rows;
    let session_row = builder.install(&mut builtins, []).await?;
    rows.push(builder.agent_row([row("AgentAnchor"), session_row]));
    let plugin = rutis_loader::LoaderPlugin::new(
        builtins,
        rutis_loader::LoaderOptions {
            catalog: builder.catalog().clone(),
            ..Default::default()
        },
    );
    let loader = plugin.handle();
    let view = root.plugin(plugin);
    let cancel = CancellationToken::new();
    wait_active(
        root,
        std::slice::from_ref(&view),
        builder.opening_timeout(),
        &cancel,
    )
    .await?;
    let assembly = json!([{ "insert": rows }]);
    let layer = serde_json::from_value(assembly.clone())
        .map_err(|error| AgentError::Build(error.to_string()))?;
    let report = loader
        .reconcile(vec![rutis_loader::Layer::new("assembly", layer)], None)
        .await
        .map_err(loader_error)?;
    if !report.failures.is_empty() || !report.issues.is_empty() {
        return Err(AgentError::Build(format!(
            "{:?} {:?}",
            report.failures, report.issues
        )));
    }
    let slot = AnchorSlot::default();
    loader
        .create_instance(root, AGENT_GROUP)
        .with(slot.clone())
        .await
        .map_err(loader_error)?;
    let anchor = slot
        .0
        .get()
        .cloned()
        .ok_or_else(|| AgentError::Build("Agent anchor did not load".into()))?;
    let agent = builder.build(loader.clone(), &anchor);
    Ok((agent, loader, assembly))
}

#[derive(Clone, Default)]
struct AnchorSlot(Arc<OnceLock<Ctx>>);

struct AgentAnchor(AnchorSlot);
impl DynPlugin for AgentAnchor {
    fn name(&self) -> &str {
        "AgentAnchor"
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> RutisFuture<'a, std::result::Result<Effect, Error>> {
        Box::pin(async move {
            self.0.0.set(ctx.clone()).map_err(|_| {
                rutis::Error::from(ErrorKind::PluginFailed("Agent anchor reloaded".into()))
            })?;
            Ok(Effect::Done)
        })
    }
}

const EVENTS_PAGE: u64 = 4096;

#[derive(Clone, Copy)]
enum Log<'a> {
    Session(&'a Session, &'a str),
    Timeline(&'a Timeline),
}
impl Log<'_> {
    async fn query(&self, query: TimelineQuery) -> Result<TimelineQueryReply> {
        match self {
            Self::Session(session, branch) => session.query(branch, query).await,
            Self::Timeline(timeline) => timeline.query(query).await,
        }
    }
    fn branch(&self) -> String {
        match self {
            Self::Session(_, branch) => (*branch).to_owned(),
            Self::Timeline(timeline) => timeline.branch_id(),
        }
    }
}

pub async fn branch_events<R: std::ops::RangeBounds<u64> + Send>(
    session: &Session,
    branch: &str,
    range: R,
) -> Result<Vec<Arc<dim_agent_types::AgentEvent>>> {
    read(
        Log::Session(session, branch),
        TimelineQueryScope::Branch,
        range,
        EVENTS_PAGE,
    )
    .await
}

pub async fn chain_events<R: std::ops::RangeBounds<u64> + Send>(
    session: &Session,
    branch: &str,
    range: R,
) -> Result<Vec<Arc<dim_agent_types::AgentEvent>>> {
    read(
        Log::Session(session, branch),
        TimelineQueryScope::Chain,
        range,
        EVENTS_PAGE,
    )
    .await
}

pub async fn chain_events_paged<R: std::ops::RangeBounds<u64> + Send>(
    session: &Session,
    branch: &str,
    range: R,
    page: u64,
) -> Result<Vec<Arc<dim_agent_types::AgentEvent>>> {
    read(
        Log::Session(session, branch),
        TimelineQueryScope::Chain,
        range,
        page,
    )
    .await
}

pub async fn timeline_events<R: std::ops::RangeBounds<u64> + Send>(
    timeline: &Timeline,
    scope: TimelineQueryScope,
    range: R,
) -> Result<Vec<Arc<dim_agent_types::AgentEvent>>> {
    read(Log::Timeline(timeline), scope, range, EVENTS_PAGE).await
}

pub async fn store_events(
    store: &dyn TimelineStore,
    key: &TimelineKey,
    range: std::ops::RangeInclusive<u64>,
) -> Result<Vec<Arc<dim_agent_types::AgentEvent>>> {
    let from = *range.start();
    let through = *range.end();
    let limit = std::num::NonZeroU64::new(through.saturating_sub(from).saturating_add(1).max(1))
        .expect("page limit is non-zero");
    let scope = TimelineReadScope {
        key: key.clone(),
        through,
        segments: vec![TimelineReadSegment {
            branch_id: key.branch_id.clone(),
            from,
            through,
            stored_through: through,
            tail: vec![],
        }],
    };
    let reply = store
        .query(
            &scope,
            &QuerySpec {
                filter: None,
                select: QuerySelect::Events,
                group_by: vec![],
                pick: None,
                order_by: vec![],
            },
            Some(&QueryPage { limit, after: None }),
        )
        .await?;
    let QueryOutput::Events { events } = reply.result else {
        unreachable!("event selection returns events")
    };
    Ok(events.into_iter().map(|row| row.event).collect())
}

pub async fn store_records(
    store: &dyn TimelineStore,
    key: &TimelineKey,
    range: std::ops::RangeInclusive<u64>,
) -> Result<Vec<StoredEvent>> {
    let events = store_events(store, key, range).await?;
    let mut records = Vec::with_capacity(events.len());
    for event in events {
        let trace = store.trace(key, event.sequence).await?;
        let batch_end = store.batch_end_at(key, event.sequence).await?;
        records.push(StoredEvent {
            event,
            trace,
            batch_end,
        });
    }
    Ok(records)
}

async fn read<R: std::ops::RangeBounds<u64> + Send>(
    log: Log<'_>,
    scope: TimelineQueryScope,
    range: R,
    page: u64,
) -> Result<Vec<Arc<dim_agent_types::AgentEvent>>> {
    use std::ops::Bound;
    let start = match range.start_bound() {
        Bound::Included(start) => *start,
        Bound::Excluded(start) => start.saturating_add(1),
        Bound::Unbounded => 1,
    }
    .max(1);
    let end = match range.end_bound() {
        Bound::Included(end) => Some(*end),
        Bound::Excluded(end) => Some(end.saturating_sub(1)),
        Bound::Unbounded => None,
    };
    let visible = match &log {
        Log::Session(session, branch) => session.sequence(branch)?,
        Log::Timeline(timeline) => timeline.committed(),
    };
    let through = end.unwrap_or(visible).min(visible);
    if start > 1 && start > through {
        return Ok(Vec::new());
    }
    let mut query = TimelineQuery {
        scope,
        from: (start > 1).then(|| dim_agent_types::TimelinePosition {
            branch_id: log.branch(),
            sequence: start,
        }),
        through: Some(through),
        include_publishing: matches!(log, Log::Timeline(_)),
        query: QuerySpec {
            filter: None,
            select: QuerySelect::Events,
            group_by: vec![],
            pick: None,
            order_by: vec![],
        },
        page: Some(QueryPage {
            limit: std::num::NonZeroU64::new(page).expect("a page keeps at least one fact"),
            after: None,
        }),
    };
    let mut events = Vec::new();
    loop {
        let reply = log.query(query.clone()).await?;
        let QueryOutput::Events { events: rows } = reply.result else {
            unreachable!("event selection returns events")
        };
        events.extend(rows.into_iter().map(|row| row.event));
        query.page.as_mut().unwrap().after = reply.next;
        if query.page.as_ref().unwrap().after.is_none() {
            break;
        }
    }
    Ok(events)
}

#[allow(
    async_fn_in_trait,
    reason = "flow tests await these directly; the trait is a fixture, never a dyn object"
)]
pub trait SessionLines {
    fn line_of(&self, line: &str) -> Result<crate::route::Line>;
    fn admit_write(&self) -> Result<()>;
    async fn submit(
        &self,
        text: String,
        mode: dim_agent_types::InputMode,
        line: &str,
    ) -> Result<Arc<dim_agent_types::AgentEvent>> {
        self.input(
            dim_agent_types::InputMessageData::text(text, Some(mode)),
            line,
        )
        .await
    }
    async fn input(
        &self,
        data: dim_agent_types::InputMessageData,
        line: &str,
    ) -> Result<Arc<dim_agent_types::AgentEvent>> {
        self.admit_write()?;
        Ok(self.line_of(line)?.context().input(data).await?.event)
    }
    async fn input_commit(
        &self,
        data: dim_agent_types::InputMessageData,
        line: &str,
    ) -> Result<(Arc<dim_agent_types::AgentEvent>, crate::InputCommit)> {
        self.admit_write()?;
        let reply = self.line_of(line)?.context().input(data).await?;
        Ok((
            reply.event,
            if reply.written {
                crate::InputCommit::Written
            } else {
                crate::InputCommit::Existing
            },
        ))
    }
    async fn inputs(
        &self,
        inputs: Vec<dim_agent_types::InputMessageData>,
        line: &str,
    ) -> Result<Vec<Arc<dim_agent_types::AgentEvent>>> {
        self.admit_write()?;
        self.line_of(line)?.context().inputs(inputs).await
    }
    async fn lookup(
        &self,
        line: &str,
        id: &str,
    ) -> Result<Option<Arc<dim_agent_types::AgentEvent>>> {
        self.line_of(line)?.context().lookup(id.to_owned()).await
    }
    fn interrupt(&self, line: &str, reason: String) -> Result<u64> {
        self.line_of(line)?.context().interrupt(reason)
    }
    async fn stop(&self, line: &str, reason: String) -> Result<u64> {
        self.line_of(line)?.context().stop(reason).await
    }
    async fn idle(&self, line: &str) -> Result<u64> {
        let idle = self.line_of(line)?.context().idle().await;
        if idle.is_ok() {
            crate::memory::trim_if_large();
        }
        idle
    }
    fn state(&self, line: &str) -> Result<crate::BranchStatus> {
        self.line_of(line)?.context().state()
    }
    fn sequence(&self, line: &str) -> Result<u64> {
        match self.line_of(line) {
            Ok(line) => Ok(line.timeline().sequence()),
            Err(error) => self.ended_head(line).ok_or(error),
        }
    }
    fn ended_head(&self, line: &str) -> Option<u64>;
    async fn query(
        &self,
        line: &str,
        query: crate::TimelineQuery,
    ) -> Result<crate::TimelineQueryReply> {
        if query.include_publishing {
            return Err(AgentError::InvalidInput(
                "a facade read stops at the published head".into(),
            ));
        }
        self.line_of(line)?.timeline().query(query).await
    }
    async fn batch_end(&self, line: &str, sequence: u64) -> Result<()> {
        self.line_of(line)?.timeline().batch_end(sequence).await
    }
    fn watch(&self, line: &str) -> Result<watch::Receiver<()>> {
        Ok(self.line_of(line)?.watch())
    }
    fn dispatch(&self, line: &str) -> Result<crate::core::DispatchSnapshot> {
        Ok(self.line_of(line)?.dispatch())
    }
    fn dispatch_watch(&self, line: &str) -> Result<watch::Receiver<crate::core::DispatchState>> {
        Ok(self.line_of(line)?.dispatch_watch())
    }
    async fn reached(&self, line: &str, sequence: u64) -> Result<()> {
        self.line_of(line)?
            .reached(sequence)
            .await
            .map_err(AgentError::from)
    }
    fn publication(&self, line: &str) -> Result<Publication> {
        Ok(self.line_of(line)?.publication())
    }
    fn branch_diagnostics(
        &self,
        line: &str,
    ) -> Result<rutis::host::diagnostics::RuntimeDiagnostics> {
        Ok(self.line_of(line)?.diagnostics())
    }
}

impl SessionLines for crate::Session {
    fn line_of(&self, line: &str) -> Result<crate::route::Line> {
        self.line(line)
    }
    fn admit_write(&self) -> Result<()> {
        if let Some(error) = self.failure() {
            return Err(error);
        }
        if self.is_closing() {
            return Err(AgentError::Closed(self.id().into()));
        }
        Ok(())
    }
    fn ended_head(&self, line: &str) -> Option<u64> {
        self.tree_handle()?.ended_head(line)
    }
}
