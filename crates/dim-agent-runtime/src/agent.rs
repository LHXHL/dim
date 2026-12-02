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
    collections::BTreeMap,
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
    /// The host's loader and the Agent instance Sessions go in.
    placement: Placement,
    /// Captured at admission, including while placement is still building.
    handle: std::sync::OnceLock<tokio::runtime::Handle>,
    entries: Mutex<BTreeMap<String, Entry>>,
    closing: CancellationToken,
    close: CloseOnce,
}
enum Entry {
    Building(watch::Receiver<Option<Result<Session>>>),
    Ready(Session),
}
/// The host-owned step of a prepared creation: creation hands it the id the
/// Session is created under, and the step commits that id's rows.
type Preparation = Box<dyn FnOnce(String) -> BoxFuture<'static, Result<()>> + Send>;
enum SessionStart {
    Create,
    Prepared(Preparation),
    Restore,
}
/// What a creation that fails undoes in the store.
enum Cleanup {
    Nothing,
    Rollback,
    Release,
}
/// How [`Agent::create_session`] creates its Session: the host-owned prepared
/// creation, which names the id it creates under, and the Session extension to
/// load.
#[derive(Default)]
pub struct CreateSessionOptions {
    prepare: Option<(String, Preparation)>,
    extension: Option<Extension>,
}
impl CreateSessionOptions {
    /// Creates the Session under `id` instead of the generated one: `prepare`
    /// receives `id`, commits that id's rows, and creation loads them once it
    /// completes. Without it, the Session is created under a generated UUIDv4.
    ///
    /// The id must be one normal path component, which is what Session
    /// command-output storage addresses ([`check_session_id`]), and have the
    /// shape every newly admitted id has ([`check_new_session_id`]);
    /// [`Agent::create_session`] rejects any other id before it prepares,
    /// writes or publishes.
    pub fn prepare<F>(mut self, id: impl Into<String>, prepare: F) -> Self
    where
        F: FnOnce(String) -> BoxFuture<'static, Result<()>> + Send + 'static,
    {
        self.prepare = Some((id.into(), Box::new(prepare)));
        self
    }
    /// Loads the Session extension `group` ([`AgentBuilder::session_extension`])
    /// for this Session only, with `value`, before main initialization.
    /// Admission and rollback remain owned by this Agent.
    pub fn extension<V: Send + Sync + 'static>(
        mut self,
        group: impl Into<String>,
        value: V,
    ) -> Self {
        self.extension = Some(extension(group, value));
        self
    }
}
/// How [`Agent::restore_session`] restores its Session: the owner
/// connection's projection gate, when it has one.
#[derive(Default)]
pub struct RestoreSessionOptions {
    protocol_version: Option<u32>,
}
impl RestoreSessionOptions {
    /// Applies the owner connection's projection gate at `protocol_version`
    /// ([`SessionConfig::exclude_codemode_below`]). Without it, the stored
    /// configuration is restored as written.
    pub fn protocol_version(mut self, protocol_version: u32) -> Self {
        self.protocol_version = Some(protocol_version);
        self
    }
}
/// Requires the single path component that Session command-output storage
/// addresses: an absolute path, a current or parent directory, and a path of
/// several components are rejected with [`AgentError::InvalidInput`].
pub fn check_session_id(id: &str) -> Result<()> {
    if !matches!(std::path::Path::new(id).components().collect::<Vec<_>>()[..],
        [std::path::Component::Normal(name)] if name == id)
    {
        return Err(AgentError::InvalidInput(format!("invalid Session id {id}")));
    }
    Ok(())
}
/// The Windows device names a directory can never be named, with or without
/// an extension: on a Windows output volume they alias the device.
const WINDOWS_DEVICE_NAMES: &[&str] = &[
    "con", "prn", "aux", "nul", "com0", "com1", "com2", "com3", "com4", "com5", "com6", "com7",
    "com8", "com9", "lpt0", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];
/// Requires the shape every newly admitted Session id has (#2204): one to
/// sixty-four characters, each a lowercase ASCII letter, digit, underscore or
/// hyphen, and never a Windows reserved device name. Lowercase ASCII has no
/// folding variants, so two ids admitted under this rule can never address
/// the same output directory on a volume that folds case; the length bound
/// and the reserved names close the Windows aliasing and overlong-name
/// hazards by construction. Only creation entries apply it — deletion, a
/// fork's source and restoration keep [`check_session_id`], so ids stored
/// before this rule stay operable.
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
    /// The service names this Agent was built with
    /// ([`AgentBuilder::catalog`]).
    pub fn catalog(&self) -> &rutis_loader::ServiceCatalog {
        self.0.builder.catalog()
    }
    /// The internal service faces and their reasons
    /// ([`AgentBuilder::faces`]).
    pub fn faces(&self) -> &crate::Faces {
        self.0.builder.faces()
    }
    /// Creates a Session. A prepared creation is created under the id its
    /// [`CreateSessionOptions::prepare`] names; a plain creation is created
    /// under a generated UUIDv4.
    pub async fn create_session(
        &self,
        config: SessionConfig,
        options: CreateSessionOptions,
    ) -> Result<Session> {
        let CreateSessionOptions { prepare, extension } = options;
        let (id, start) = match prepare {
            Some((id, prepare)) => {
                check_session_id(&id)?;
                check_new_session_id(&id)?;
                (id, SessionStart::Prepared(prepare))
            }
            None => (Uuid::new_v4().to_string(), SessionStart::Create),
        };
        self.create(id, config, start, extension).await
    }
    /// Restores the original Session identity and its stored configuration,
    /// applying the projection gate [`RestoreSessionOptions`] names.
    pub async fn restore_session(
        &self,
        id: String,
        options: RestoreSessionOptions,
    ) -> Result<Session> {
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
        let session = self.create(id, config, SessionStart::Restore, None).await?;
        crate::memory::trim_if_large();
        Ok(session)
    }
    async fn create(
        &self,
        id: String,
        config: SessionConfig,
        start: SessionStart,
        extension: Option<Extension>,
    ) -> Result<Session> {
        if self.0.closing.is_cancelled() {
            return Err(AgentError::Closed("agent".into()));
        }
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
                        // Ready is decided with the Session's faults held: a
                        // report that completed by now keeps it out of the
                        // published set, and one that waits for this decision
                        // is a fault of the published Session (#1955).
                        let faults = session.0.owner.lifecycle.faults.hold();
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
    /// Snapshot of the tree hosting this Agent's Session subtrees.
    pub fn diagnostics(&self) -> Option<rutis::host::diagnostics::RuntimeDiagnostics> {
        Some(self.0.placement.anchor.diagnostics())
    }
    /// Checks how the live assembly is written, over one diagnostics snapshot:
    /// for every Session and branch this Agent hosts, that its profile's
    /// required rows and the required views its scope handed, with the plugins
    /// below them, are `Active`, that no plugin
    /// requires a service it does not declare (including reads rejected
    /// before provider lookup), that every declared read
    /// is among the reader's resolved dependencies, and that no scoped service
    /// is provided without an instance key. Optional reads do not require a
    /// dependency declaration. Each plugin is checked once, by the
    /// innermost scope that contains it, and names the Session it belongs to
    /// and, for a branch plugin, the branch. It reports every finding rather
    /// than the first, and nothing for a sound assembly. The loader's rows are
    /// read once per call; each scope still walks one whole snapshot, so the
    /// cost grows with the square of the live Sessions.
    ///
    /// Creation does not run this. A test that wants the check creates the
    /// Session, branch or scope it wants covered, then calls this once; a
    /// plugin's own tests do the same for the assembly they build.
    ///
    /// A check that could not inspect a Session is an `Err`, never an empty
    /// list: a Session whose loaded assembly is already gone. `Ok` with no
    /// findings means every live scope was inspected and is sound.
    pub fn check_assembly(&self) -> Result<Vec<AssemblyFinding>> {
        let placement = &self.0.placement;
        let snapshot = placement.anchor.diagnostics();
        // Every Session of an Agent is placed by the same loader, so one pass
        // over its rows covers all of them.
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
            /// One scope of a Session: its view, the loader row ids its
            /// profile requires, the required views creation awaited and the
            /// branch.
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
    /// The Session `id` with its router, for the mechanism caller that owns the
    /// index (Agents) to route by id. Only the runtime builds the handle
    /// (`RoutedSession::new` is crate-private), so a crate holding a bare
    /// [`Session`] has no path to the router: no facade method and no free
    /// function takes one to a scope.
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
        // The close keeps the Agent alive until its Sessions are closed.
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
            // A creation abandoned before its instance was found still
            // shuts that instance down; the close ends after it.
            let abandoned = &_owner.0.assembly.abandoned;
            abandoned.close();
            abandoned.wait().await;
            AgentError::aggregate(errors)
        })
    }
}
/// What uses a Session: an owner of accepted detached work holding it, or a
/// line with a turn running or work its dispatch has not reached.
/// [`Session::in_use`] reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InUse {
    /// A [`SessionHold`] exists.
    Held,
    /// A line has a turn running, or accepted work its dispatch has not
    /// reached. A line that failed or is closing has neither.
    Running,
}
#[derive(Clone)]
pub struct Session(Arc<SessionInner>);

/// An idle Session with branch writes and new activity holds paused. Dropping
/// this guard resumes admission; closing the Session still settles normally.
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
    /// Publication: starts fault supervision and lets Session capabilities
    /// begin the background work they deferred during assembly.
    fn activate(&self) {
        self.0.owner.lifecycle.advance(SessionPhase::Active);
        let weak = Arc::downgrade(&self.0);
        let mut faults = self.0.owner.lifecycle.faults.watch();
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
    pub fn created_at(&self) -> u64 {
        self.0.created_at
    }
    fn published(&self, id: &str) -> Result<Arc<BranchRuntime>> {
        #[cfg(feature = "testing")]
        crate::testing::lifecycle(self.id(), id);
        self.0.tree.published(id)
    }
    pub async fn configure(
        &self,
        update: ConfigureUpdate,
        branch: &str,
    ) -> Result<ConfigureOutcome> {
        if let Some(error) = self.0.owner.lifecycle.faults.failure() {
            return Err(error);
        }
        if self.0.owner.closing.is_cancelled() {
            return Err(AgentError::Closed(self.id().into()));
        }
        self.published(branch)?.configure(update).await
    }
    /// The Session scope and its capability plugins; branches are reported separately.
    pub fn diagnostics(&self) -> Result<rutis::host::diagnostics::RuntimeDiagnostics> {
        let loaded = self.0.owner.loaded()?;
        Ok(scope_diagnostics(
            &loaded.ctx,
            self.0.view.id,
            &loaded.children,
        ))
    }
    pub fn get<S: Clone + Send + Sync + 'static>(&self, branch: &str) -> Result<Option<S>> {
        let line = self.published(branch)?;
        Ok(line.state_cell::<S>().map(|cell| cell.get()))
    }
    /// Reads a capability service from the requested branch.
    pub fn service<T: ?Sized + PublicService>(&self, branch: &str) -> Result<Arc<T>> {
        self.published(branch)?.public::<T>()
    }
    /// Reads a service of the Session group from the currently loaded
    /// Session subtree.
    pub fn session_service<T: ?Sized + PublicService>(&self) -> Result<Arc<T>> {
        self.0.owner.session_face::<T>()
    }
    /// The line `id` as the facade read it, for the flow-test fixture: the
    /// tree answers an ended line with `BranchEnded` and an unknown one with
    /// `UnknownBranch`, and a line that is closing stays readable until it is
    /// gone.
    #[cfg(feature = "testing")]
    pub(crate) fn line_for_test(&self, id: &str) -> Result<crate::route::Line> {
        self.published(id).map(crate::route::Line::of)
    }
    /// The tree's assembly handle, for the flow-test binding.
    #[cfg(feature = "testing")]
    pub(crate) fn tree_handle(&self) -> Option<Arc<dyn TimelineLifecycle>> {
        Some(self.0.tree.clone())
    }
    /// This Session with its router, when its owning instance provides one:
    /// the runtime alone builds the handle, so a bare [`Session`] has no path
    /// to it.
    pub(crate) fn routed(&self) -> Option<crate::route::RoutedSession> {
        let loaded = self.0.owner.loaded().ok()?;
        let scope = loaded.ctx.get_at::<crate::route::SessionScope>(
            &loaded.scope.key::<crate::route::SessionScope>(),
        )?;
        Some(crate::route::RoutedSession::new(self.clone(), scope))
    }
    /// The instance of the loaded Session subtree, so a host can find the
    /// loader rows this Session runs. Keys under it stay readable only from
    /// inside the Session, so it opens no service beyond the
    /// [`PublicService`] reads above.
    pub fn instance(&self) -> Result<rutis::host::InstanceId> {
        Ok(self.0.owner.loaded()?.scope.instance)
    }
    pub fn on<S: Clone + Send + Sync + 'static>(
        &self,
        branch: &str,
    ) -> Result<Option<watch::Receiver<S>>> {
        let line = self.published(branch)?;
        Ok(line.state_cell::<S>().map(|cell| cell.subscribe()))
    }
    /// True when instance release preserves the stored Session for later use.
    pub fn is_unloading(&self) -> bool {
        self.0.owner.unloading.is_cancelled()
    }
    /// True from the moment close starts; the Session accepts no new input.
    pub fn is_closing(&self) -> bool {
        self.0.owner.closing.is_cancelled()
    }
    /// The runtime fault that stopped this Session, if any; separate from cleanup.
    pub fn failure(&self) -> Option<AgentError> {
        self.0.owner.lifecycle.faults.failure()
    }
    /// Resolves when this Session starts closing, including owner-initiated teardown.
    pub async fn closing(&self) {
        self.0.owner.closing.cancelled().await;
    }
    /// Observes complete Session cleanup without initiating it.
    pub fn closed(&self) -> BoxFuture<'static, Result<()>> {
        self.0.close.wait()
    }
    /// What uses this Session, or `None` when nothing does: a [`SessionHold`],
    /// or a line with a turn running or work its dispatch has not reached. A
    /// line that failed or is closing keeps nothing. A query that freezes,
    /// refuses and unloads nothing; [`Self::unload_if_idle`] takes its own,
    /// stricter reading under each branch's commit lock before it releases
    /// the instance.
    pub fn in_use(&self) -> Option<InUse> {
        if self.0.owner.lifecycle.held() {
            return Some(InUse::Held);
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
    /// The host must exclude new uses while checking and releasing an instance.
    /// Idle release records no stop events and emits no business close notice.
    /// Every branch is checked while its commit lock is held; only when all
    /// pass and no [`SessionHold`] exists is each frozen at that tail, and it
    /// stays frozen until its dispatch stops so nothing slips past the release.
    /// A branch whose own close has finished has nothing left to release and
    /// is skipped; one still closing refuses the release.
    /// Finalizers commit afterwards. A refused release never freezes a branch,
    /// so appends only wait briefly; a hold held at the call refuses it
    /// without taking a lock.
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

    /// Atomically pauses an idle Session without closing it or writing facts.
    /// The host must exclude new Session uses until it drops the guard. Refusal
    /// changes nothing and never waits for a branch commit lock or active work.
    pub fn pause_if_idle(&self) -> Option<SessionPause> {
        let lifecycle = &self.0.owner.lifecycle;
        if self.is_closing() || self.failure().is_some() || self.in_use().is_some() {
            return None;
        }
        // Every branch is checked under its commit lock before any is frozen,
        // so a refused release never rejects a concurrent append.
        // This is the only path holding several commit locks at once; taking
        // them in id order keeps concurrent releases from deadlocking (ABBA,
        // idle-unload.md §6.1).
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
            if let Some(error) = this.0.owner.lifecycle.faults.failure() {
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
        // A Session's close starts when it is called; nothing waits for it
        // here.
        for entry in self.entries.get_mut().unwrap().values() {
            if let Entry::Ready(session) = entry {
                drop(session.close());
            }
        }
    }
}

/// Whether `ancestor` is above `id` in the snapshot's parent links.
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
