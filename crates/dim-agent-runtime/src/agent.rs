use crate::*;
use crate::{
    assembly::{
        Assembly, BuiltSession, Extension, Placement, SessionInitialization, build_session,
        check_scope, scope_diagnostics, shutdown_scope,
    },
    core::TailLock,
    lifecycle::{CloseOnce, guarded},
};
use rutis::host::{CtxHost, FiberView};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, Weak},
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[derive(Clone)]
pub struct Agent(Arc<AgentInner>);
struct AgentInner {
    builder: AgentBuilder,
    assembly: Assembly,
    placement: Placement,
    handle: std::sync::OnceLock<tokio::runtime::Handle>,
    entries: Mutex<BTreeMap<String, Entry>>,
    closing: CancellationToken,
    close: CloseOnce,
}
enum Entry {
    Building(watch::Receiver<Option<Result<Session>>>),
    Ready(Session),
}
type Preparation = Box<dyn FnOnce(String) -> BoxFuture<'static, Result<()>> + Send>;
enum SessionStart {
    Create,
    Prepared(Preparation),
    Restore,
}
enum Cleanup {
    Nothing,
    Rollback,
    Release,
}
#[derive(Default)]
pub struct CreateSessionOptions {
    id: Option<String>,
    prepare: Option<(String, Preparation)>,
    extension: Option<Extension>,
}
impl CreateSessionOptions {
    pub fn id(mut self, id: impl Into<String>) -> Self {
        self.id = Some(id.into());
        self
    }
    pub fn prepare<F>(mut self, id: impl Into<String>, prepare: F) -> Self
    where
        F: FnOnce(String) -> BoxFuture<'static, Result<()>> + Send + 'static,
    {
        self.prepare = Some((id.into(), Box::new(prepare)));
        self
    }
    pub fn extension<V: Send + Sync + 'static>(
        mut self,
        group: impl Into<String>,
        value: V,
    ) -> Self {
        self.extension = Some(extension(group, value));
        self
    }
}
#[derive(Default)]
pub struct RestoreSessionOptions {
    protocol_version: Option<u32>,
    environments: Option<(String, Option<SessionEnvironmentsConfig>, BTreeSet<String>)>,
}
impl RestoreSessionOptions {
    pub fn protocol_version(mut self, protocol_version: u32) -> Self {
        self.protocol_version = Some(protocol_version);
        self
    }
    pub fn environments(
        mut self,
        cwd: impl Into<String>,
        environments: Option<SessionEnvironmentsConfig>,
        on_demand_envs: BTreeSet<String>,
    ) -> Self {
        self.environments = Some((cwd.into(), environments, on_demand_envs));
        self
    }
}
pub fn check_session_id(id: &str) -> Result<()> {
    if !matches!(std::path::Path::new(id).components().collect::<Vec<_>>()[..],
        [std::path::Component::Normal(name)] if name == id)
    {
        return Err(AgentError::InvalidInput(format!("invalid Session id {id}")));
    }
    Ok(())
}
const WINDOWS_DEVICE_NAMES: &[&str] = &[
    "con", "prn", "aux", "nul", "com0", "com1", "com2", "com3", "com4", "com5", "com6", "com7",
    "com8", "com9", "lpt0", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];
pub fn check_new_session_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > 64
        || !id.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_' || byte == b'-'
        })
        || WINDOWS_DEVICE_NAMES.contains(&id)
    {
        return Err(AgentError::InvalidInput(format!("invalid Session id {id}")));
    }
    Ok(())
}
impl Agent {
    pub(crate) fn new(builder: AgentBuilder, assembly: Assembly, placement: Placement) -> Self {
        Self(Arc::new(AgentInner {
            builder,
            placement,
            handle: std::sync::OnceLock::new(),
            assembly,
            entries: Mutex::new(BTreeMap::new()),
            closing: CancellationToken::new(),
            close: CloseOnce::default(),
        }))
    }
    pub fn catalog(&self) -> &rutis_loader::ServiceCatalog {
        self.0.builder.catalog()
    }
    pub fn faces(&self) -> &crate::Faces {
        self.0.builder.faces()
    }
    pub async fn create_session(
        &self,
        config: SessionConfig,
        options: CreateSessionOptions,
    ) -> Result<Session> {
        let CreateSessionOptions {
            id,
            prepare,
            extension,
        } = options;
        let (id, start) = match prepare {
            Some((id, prepare)) => {
                check_session_id(&id)?;
                check_new_session_id(&id)?;
                (id, SessionStart::Prepared(prepare))
            }
            None => match id {
                Some(id) => {
                    check_session_id(&id)?;
                    check_new_session_id(&id)?;
                    (id, SessionStart::Create)
                }
                None => (Uuid::new_v4().to_string(), SessionStart::Create),
            },
        };
        self.create(id, config, start, extension).await
    }
    pub async fn restore_session(
        &self,
        id: String,
        options: RestoreSessionOptions,
    ) -> Result<Session> {
        self.check_anchor()?;
        let mut config = self
            .0
            .assembly
            .store
            .session_config(&id)
            .await?
            .ok_or_else(|| AgentError::Storage(format!("unknown session {id}")))?;
        if let Some(protocol_version) = options.protocol_version {
            config.exclude_codemode_below(protocol_version);
        }
        if let Some((cwd, environments, on_demand_envs)) = options.environments {
            config.cwd = cwd;
            config.environments = environments;
            config.on_demand_envs = on_demand_envs;
        }
        let session = self.create(id, config, SessionStart::Restore, None).await?;
        crate::memory::trim_if_large();
        Ok(session)
    }
    fn check_anchor(&self) -> Result<()> {
        if self.0.closing.is_cancelled() {
            return Err(AgentError::Closed("agent".into()));
        }
        if !self
            .0
            .placement
            .anchor
            .scope()
            .iter()
            .any(|scope| scope.group == AGENT_GROUP)
        {
            return Err(AgentError::Build(format!(
                "anchor context has no enclosing {AGENT_GROUP} instance; create an {AGENT_GROUP} instance with Loader::create_instance and pass a Ctx from inside it to AgentBuilder::build"
            )));
        }
        Ok(())
    }
    async fn create(
        &self,
        id: String,
        config: SessionConfig,
        start: SessionStart,
        extension: Option<Extension>,
    ) -> Result<Session> {
        self.check_anchor()?;
        let assembly = self.0.assembly.clone();
        let (send, mut recv) = watch::channel(None);
        {
            let mut entries = self.0.entries.lock().unwrap();
            if self.0.closing.is_cancelled() {
                return Err(AgentError::Closed("agent".into()));
            }
            if entries.contains_key(&id) {
                return Err(AgentError::InvalidInput(format!(
                    "session {id} is already loaded"
                )));
            }
            self.0.handle.get_or_init(tokio::runtime::Handle::current);
            entries.insert(id.clone(), Entry::Building(recv.clone()));
        }
        let owner = self.clone();
        tokio::spawn(async move {
            let mut cleanup = Cleanup::Nothing;
            let mut result = async {
                let placement = owner.0.placement.clone();
                let initialization = match start {
                    SessionStart::Create => {
                        assembly.store.create_session(&id, &config).await?;
                        cleanup = Cleanup::Rollback;
                        SessionInitialization::New
                    }
                    SessionStart::Prepared(prepare) => {
                        prepare(id.clone()).await?;
                        cleanup = Cleanup::Rollback;
                        SessionInitialization::Prepared(assembly.store.branches(&id).await?)
                    }
                    SessionStart::Restore => {
                        cleanup = Cleanup::Release;
                        SessionInitialization::Restore(assembly.store.branches(&id).await?)
                    }
                };
                build_session(
                    &placement,
                    assembly,
                    id.clone(),
                    config,
                    owner.0.closing.child_token(),
                    initialization,
                    extension,
                )
                .await
                .map(Session::start)
            }
            .await;
            if let Err(error) = &result {
                tracing::error!(session_id = %id, %error, "Session failed to build");
            }
            #[cfg(feature = "testing")]
            if result.is_ok() {
                crate::testing::publishing(&id).await;
            }
            let unpublished = {
                let mut entries = owner.0.entries.lock().unwrap();
                match &result {
                    Ok(session) if !owner.0.closing.is_cancelled() => {
                        let faults = session.0.owner.activity.faults().hold();
                        if faults.failure().is_some() {
                            Some(session.clone())
                        } else {
                            *session.0.agent.lock().unwrap() = Arc::downgrade(&owner.0);
                            entries.insert(id.clone(), Entry::Ready(session.clone()));
                            session.activate();
                            None
                        }
                    }
                    Ok(session) => Some(session.clone()),
                    Err(_) => None,
                }
            };
            if let Some(session) = unpublished {
                let reason = session.failure().unwrap_or_else(|| {
                    AgentError::Cancelled("agent closed during initialization".into())
                });
                result = match session.close().await {
                    Ok(()) => Err(reason),
                    Err(cleanup) => Err(reason.with_cleanup(cleanup)),
                };
            }
            if let Err(failure) = result {
                let cleanup = match cleanup {
                    Cleanup::Nothing => Ok(()),
                    Cleanup::Rollback => owner.0.assembly.store.rollback_session(&id).await,
                    Cleanup::Release => owner.0.assembly.store.release_session(&id).await,
                };
                result = Err(match cleanup {
                    Ok(()) => failure,
                    Err(cleanup) => failure.with_cleanup(cleanup),
                });
            }
            if result.is_err() {
                owner.0.entries.lock().unwrap().remove(&id);
            }
            send.send_replace(Some(result));
        });
        loop {
            if let Some(value) = recv.borrow().clone() {
                return value;
            }
            recv.changed()
                .await
                .map_err(|_| AgentError::fault("session build", "task exited without result"))?;
        }
    }
    pub fn diagnostics(&self) -> Option<rutis::host::diagnostics::RuntimeDiagnostics> {
        Some(self.0.placement.anchor.diagnostics())
    }
    pub fn check_assembly(&self) -> Result<Vec<AssemblyFinding>> {
        let placement = &self.0.placement;
        let snapshot = placement.anchor.diagnostics();
        let rows = scope_rows(&placement.loader);
        let parents: std::collections::HashMap<_, _> = snapshot
            .plugins
            .iter()
            .map(|plugin| (plugin.id, plugin.parent))
            .collect();
        let mut findings = Vec::new();
        for session in self.sessions() {
            let owner = &session.0.owner;
            let loaded = owner.loaded().map_err(|_| {
                AgentError::fault(
                    "assembly check",
                    format!("Session {} has no loaded assembly", session.id()),
                )
            })?;
            let branches: Vec<_> = session
                .0
                .tree
                .published_ids()
                .into_iter()
                .filter_map(|id| session.0.tree.published(&id).ok())
                .collect();
            type Scope<'a> = (
                &'a FiberView,
                &'a [String],
                &'a [FiberView],
                Option<&'a str>,
            );
            let mut scopes: Vec<Scope> =
                vec![(&session.0.view, &loaded.required[..], &loaded.awaited, None)];
            for branch in &branches {
                scopes.push((
                    branch.scope_view(),
                    branch.required_rows(),
                    branch.awaited(),
                    Some(branch.id()),
                ));
            }
            for (view, required, parts, branch) in scopes.iter().copied() {
                let nested: Vec<FiberView> = scopes
                    .iter()
                    .filter(|(other, _, _, _)| {
                        other.id != view.id && below(&parents, other.id, view.id)
                    })
                    .map(|(other, _, _, _)| (*other).clone())
                    .collect();
                check_scope(
                    &snapshot,
                    &rows,
                    view,
                    required,
                    parts,
                    &nested,
                    (session.id(), branch),
                    &mut findings,
                );
            }
        }
        Ok(findings)
    }
    pub fn sessions(&self) -> Vec<Session> {
        self.0
            .entries
            .lock()
            .unwrap()
            .values()
            .filter_map(|e| match e {
                Entry::Ready(s) => Some(s.clone()),
                _ => None,
            })
            .collect()
    }
    pub fn routed_session(&self, id: &str) -> Option<crate::route::RoutedSession> {
        self.get_session(id)?.routed()
    }
    pub fn get_session(&self, id: &str) -> Option<Session> {
        match self.0.entries.lock().unwrap().get(id) {
            Some(Entry::Ready(s)) => Some(s.clone()),
            _ => None,
        }
    }
    pub fn close(&self) -> BoxFuture<'static, Result<()>> {
        let entries = self.0.entries.lock().unwrap();
        self.0.closing.cancel();
        let Some(handle) = self.0.handle.get() else {
            return Box::pin(async { Ok(()) });
        };
        let mut pending = Vec::new();
        let mut sessions = Vec::new();
        for entry in entries.values() {
            match entry {
                Entry::Building(result) => pending.push(result.clone()),
                Entry::Ready(session) => sessions.push(session.clone()),
            }
        }
        let owner = self.clone();
        self.0.close.start(handle, async move {
            let _owner = owner;
            let mut errors = vec![];
            for mut result in pending {
                while result.borrow().is_none() {
                    if result.changed().await.is_err() {
                        break;
                    }
                }
                match result.borrow().clone() {
                    Some(Err(error)) => errors.extend(error.without_cancellation()),
                    None => errors.push(AgentError::fault(
                        "session build",
                        "build ended without a result",
                    )),
                    Some(Ok(session)) => sessions.push(session),
                }
            }
            for session in sessions {
                if let Err(error) = session.close().await {
                    errors.push(error);
                }
            }
            let abandoned = &_owner.0.assembly.abandoned;
            abandoned.close();
            abandoned.wait().await;
            AgentError::aggregate(errors)
        })
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InUse {
    Held,
    Running,
}
#[derive(Clone)]
pub struct Session(Arc<SessionInner>);

pub struct SessionPause {
    session: Session,
    branches: Vec<Arc<BranchRuntime>>,
}

impl Drop for SessionPause {
    fn drop(&mut self) {
        if self.session.is_closing() {
            return;
        }
        for branch in &self.branches {
            branch.timeline().thaw();
        }
        self.session.0.owner.lifecycle.resume_holds();
    }
}

struct SessionInner {
    owner: Arc<SessionAssembly>,
    view: FiberView,
    handle: tokio::runtime::Handle,
    tree: Arc<dyn TimelineLifecycle>,
    created_at: u64,
    close: CloseOnce,
    agent: Mutex<Weak<AgentInner>>,
    supervisor: Mutex<Option<tokio::task::JoinHandle<()>>>,
}
impl Session {
    fn start(built: BuiltSession) -> Self {
        let BuiltSession { owner, view, tree } = built;
        Self(Arc::new(SessionInner {
            owner,
            view,
            handle: tokio::runtime::Handle::current(),
            tree,
            created_at: crate::core::unix_millis(),
            close: CloseOnce::default(),
            agent: Mutex::new(Weak::new()),
            supervisor: Mutex::new(None),
        }))
    }
    fn activate(&self) {
        self.0.owner.lifecycle.advance(SessionPhase::Active);
        let weak = Arc::downgrade(&self.0);
        let mut faults = self.0.owner.activity.faults().watch();
        let stop = self.0.owner.closing.clone();
        let supervisor = tokio::spawn(async move {
            loop {
                if faults.borrow().is_some() {
                    if let Some(inner) = weak.upgrade() {
                        let session = Session(inner);
                        drop(session.close());
                    }
                    return;
                }
                tokio::select! {_=stop.cancelled()=>return,_=faults.changed()=>{}}
            }
        });
        *self.0.supervisor.lock().unwrap() = Some(supervisor);
    }
    pub fn id(&self) -> &str {
        &self.0.owner.id
    }
    pub fn config(&self) -> &SessionConfig {
        &self.0.owner.config
    }
    pub fn is_restored(&self) -> bool {
        self.0.owner.restored
    }
    pub fn created_at(&self) -> u64 {
        self.0.created_at
    }
    fn published(&self, id: &str) -> Result<Arc<BranchRuntime>> {
        #[cfg(feature = "testing")]
        crate::testing::lifecycle(self.id(), id);
        self.0.tree.published(id)
    }
    pub fn diagnostics(&self) -> Result<rutis::host::diagnostics::RuntimeDiagnostics> {
        let loaded = self.0.owner.loaded()?;
        Ok(scope_diagnostics(
            &loaded.ctx,
            self.0.view.id,
            &loaded.children,
        ))
    }
    pub fn session_service<T: ?Sized + PublicService>(&self) -> Result<Arc<T>> {
        self.0.owner.session_face::<T>()
    }
    pub fn line(&self, id: &str) -> Result<crate::route::Line> {
        self.published(id).map(crate::route::Line::of)
    }
    #[cfg(feature = "testing")]
    pub(crate) fn tree_handle(&self) -> Option<Arc<dyn TimelineLifecycle>> {
        Some(self.0.tree.clone())
    }
    pub(crate) fn routed(&self) -> Option<crate::route::RoutedSession> {
        let loaded = self.0.owner.loaded().ok()?;
        let scope = loaded.ctx.get_at::<crate::route::SessionScope>(
            &loaded.scope.key::<crate::route::SessionScope>(),
        )?;
        Some(crate::route::RoutedSession::new(self.clone(), scope))
    }
    pub fn instance(&self) -> Result<rutis::host::InstanceId> {
        Ok(self.0.owner.loaded()?.scope.instance)
    }
    pub fn is_unloading(&self) -> bool {
        self.0.owner.unloading.is_cancelled()
    }
    pub fn is_closing(&self) -> bool {
        self.0.owner.closing.is_cancelled()
    }
    pub fn failure(&self) -> Option<AgentError> {
        self.0.owner.activity.faults().failure()
    }
    pub async fn closing(&self) {
        self.0.owner.closing.cancelled().await;
    }
    pub fn closed(&self) -> BoxFuture<'static, Result<()>> {
        self.0.close.wait()
    }
    pub fn in_use(&self) -> Option<InUse> {
        if self.0.owner.lifecycle.held() {
            return Some(InUse::Held);
        }
        if self.is_closing() || self.failure().is_some() {
            return None;
        }
        self.0
            .tree
            .published_ids()
            .into_iter()
            .any(|id| {
                self.0
                    .tree
                    .published(&id)
                    .map_or(true, |branch| branch.is_running())
            })
            .then_some(InUse::Running)
    }
    pub async fn unload_if_idle(&self) -> Result<bool> {
        if self.0.owner.assembly.ephemeral_store.is_some() {
            return Ok(false);
        }
        let Some(_pause) = self.pause_if_idle() else {
            return Ok(false);
        };
        self.0.owner.unloading.cancel();
        self.finish(true).await?;
        Ok(true)
    }

    pub fn pause_if_idle(&self) -> Option<SessionPause> {
        let lifecycle = &self.0.owner.lifecycle;
        if self.is_closing() || self.failure().is_some() || self.in_use().is_some() {
            return None;
        }
        let mut branches = self.0.tree.published_ids();
        branches.sort();
        let handles = branches
            .iter()
            .map(|id| self.0.tree.published(id).ok())
            .collect::<Option<Vec<_>>>()?
            .into_iter()
            .filter(|branch| !branch.is_closed())
            .collect::<Vec<_>>();
        let tails = handles
            .iter()
            .map(|branch| branch.lock_idle())
            .collect::<Option<Vec<_>>>()?;
        if !lifecycle.refuse_holds() {
            return None;
        }
        tails.into_iter().for_each(TailLock::freeze);
        Some(SessionPause {
            session: self.clone(),
            branches: handles,
        })
    }
    pub fn close(&self) -> BoxFuture<'static, Result<()>> {
        self.finish(false)
    }
    fn finish(&self, unloading: bool) -> BoxFuture<'static, Result<()>> {
        self.0.owner.closing.cancel();
        self.0.owner.lifecycle.advance(SessionPhase::Closing);
        let this = self.clone();
        self.0.close.start(&self.0.handle, async move {
            let span = tracing::info_span!(
                "session.close",
                session_id = %this.id(),
                outcome = tracing::field::Empty,
            );
            let mut errors = vec![];
            this.0.tree.begin_close();
            if let Some(error) = this.0.owner.activity.faults().failure() {
                for id in this.0.tree.published_ids() {
                    if let Ok(branch) = this.0.tree.published(&id) {
                        branch.mark_failure(&error);
                    }
                }
            }
            if unloading {
                for id in this.0.tree.published_ids() {
                    if let Ok(branch) = this.0.tree.published(&id)
                        && let Err(error) = branch.unload().await
                    {
                        errors.push(error);
                    }
                }
            }
            if let Err(error) = guarded("tree.close", async { this.0.tree.close().await }).await {
                errors.push(error);
            }
            let children = this
                .0
                .owner
                .loaded
                .lock()
                .unwrap()
                .as_ref()
                .map(|loaded| loaded.children.clone())
                .unwrap_or_default();
            let children = crate::assembly::with_copies(&children, &this.0.owner.copies);
            if let Err(e) = shutdown_scope(&this.0.view, &children).await {
                errors.push(e);
            }
            if let Err(error) = guarded("storage.release_session", async {
                this.0.owner.assembly.store.release_session(this.id()).await
            })
            .await
            {
                errors.push(error);
            }
            this.0.owner.lifecycle.advance(SessionPhase::Closed);
            let supervisor = this.0.supervisor.lock().unwrap().take();
            if let Some(task) = supervisor
                && let Err(e) = task.await
            {
                errors.push(AgentError::fault("session supervisor", e.to_string()));
            }
            if let Some(agent) = this.0.agent.lock().unwrap().upgrade() {
                agent.entries.lock().unwrap().remove(this.id());
                if let Some(store) = &agent.assembly.ephemeral_store {
                    store.remove_session(this.id());
                }
            }
            *this.0.owner.loaded.lock().unwrap() = None;
            span.record(
                "outcome",
                if errors.is_empty() {
                    "returned"
                } else {
                    "failure"
                },
            );
            AgentError::aggregate(errors)
        })
    }
}

fn extension<V: Send + Sync + 'static>(group: impl Into<String>, value: V) -> Extension {
    Extension {
        group: group.into(),
        configure: Box::new(move |create| create.with(value)),
    }
}

impl Drop for AgentInner {
    fn drop(&mut self) {
        self.closing.cancel();
        for entry in self.entries.get_mut().unwrap().values() {
            if let Entry::Ready(session) = entry {
                drop(session.close());
            }
        }
    }
}

fn below(
    parents: &std::collections::HashMap<rutis::host::PluginId, Option<rutis::host::PluginId>>,
    mut id: rutis::host::PluginId,
    ancestor: rutis::host::PluginId,
) -> bool {
    while let Some(Some(parent)) = parents.get(&id) {
        if *parent == ancestor {
            return true;
        }
        id = *parent;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn create_session_rejects_anchor_without_enclosing_agent_group() {
        let root = rutis::Ctx::root().unwrap();
        let builder = AgentBuilder::new(AgentConfig::default());
        let plugin = rutis_loader::LoaderPlugin::new(
            Modules::new(),
            rutis_loader::LoaderOptions {
                catalog: builder.catalog().clone(),
                ..Default::default()
            },
        );
        let loader = plugin.handle();
        let _view = root.plugin(plugin);
        let agent = builder.build(loader, &root);
        let error = agent
            .create_session(SessionConfig::default(), CreateSessionOptions::default())
            .await
            .err()
            .expect("missing agent group must fail");
        assert!(
            matches!(&error, AgentError::Build(message) if message.contains(AGENT_GROUP)),
            "expected Build error naming {AGENT_GROUP}, got {error:?}"
        );
        agent.close().await.unwrap();
        root.shutdown().await.unwrap();
    }

    struct SlowConfigStore {
        inner: MemoryTimelineStore,
        config_reads: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl TimelineStore for SlowConfigStore {
        fn query<'a>(
            &'a self,
            scope: &'a TimelineReadScope,
            query: &'a crate::QuerySpec,
            page: Option<&'a crate::QueryPage>,
        ) -> BoxFuture<'a, Result<crate::QueryResult>> {
            self.inner.query(scope, query, page)
        }
        fn create_session<'a>(
            &'a self,
            session_id: &'a str,
            config: &'a SessionConfig,
        ) -> BoxFuture<'a, Result<()>> {
            self.inner.create_session(session_id, config)
        }
        fn rollback_session<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, Result<()>> {
            self.inner.rollback_session(session_id)
        }
        fn release_session<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, Result<()>> {
            self.inner.release_session(session_id)
        }
        fn session_config<'a>(
            &'a self,
            session_id: &'a str,
        ) -> BoxFuture<'a, Result<Option<SessionConfig>>> {
            let reads = self.config_reads.clone();
            Box::pin(async move {
                reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                self.inner.session_config(session_id).await
            })
        }
        fn branches<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, Result<Vec<StoredBranch>>> {
            self.inner.branches(session_id)
        }
        fn head<'a>(&'a self, key: &'a TimelineKey) -> BoxFuture<'a, Result<u64>> {
            self.inner.head(key)
        }
        fn append(
            &self,
            key: TimelineKey,
            events: Vec<StoredEvent>,
            publish: PublishCallback,
        ) -> Result<()> {
            self.inner.append(key, events, publish)
        }
        fn batch_end<'a>(
            &'a self,
            key: &'a TimelineKey,
            sequence: u64,
        ) -> BoxFuture<'a, Result<()>> {
            self.inner.batch_end(key, sequence)
        }
        fn trace<'a>(
            &'a self,
            key: &'a TimelineKey,
            sequence: u64,
        ) -> BoxFuture<'a, Result<Option<TimelineTrace>>> {
            self.inner.trace(key, sequence)
        }
    }

    #[tokio::test]
    async fn restore_session_rejects_anchor_without_enclosing_agent_group_before_store_io() {
        let root = rutis::Ctx::root().unwrap();
        let config_reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut builder = AgentBuilder::new(AgentConfig::default());
        builder.timeline_store(TimelineStoreBinding::new(Arc::new(SlowConfigStore {
            inner: MemoryTimelineStore::default(),
            config_reads: config_reads.clone(),
        })));
        let plugin = rutis_loader::LoaderPlugin::new(
            Modules::new(),
            rutis_loader::LoaderOptions {
                catalog: builder.catalog().clone(),
                ..Default::default()
            },
        );
        let loader = plugin.handle();
        let _view = root.plugin(plugin);
        let agent = builder.build(loader, &root);
        let result = tokio::time::timeout(
            std::time::Duration::from_millis(200),
            agent.restore_session("missing".into(), RestoreSessionOptions::default()),
        )
        .await
        .expect("restore_session must fail before waiting on store I/O");
        let error = result.err().expect("missing agent group must fail");
        assert!(
            matches!(&error, AgentError::Build(message) if message.contains(AGENT_GROUP)),
            "expected Build error naming {AGENT_GROUP}, got {error:?}"
        );
        assert_eq!(
            config_reads.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "restore_session must not call session_config when anchor lacks {AGENT_GROUP}"
        );
        agent.close().await.unwrap();
        root.shutdown().await.unwrap();
    }
}
