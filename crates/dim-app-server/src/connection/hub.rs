use super::*;

type SubmissionKey = (String, String);
type SubmissionGateMap = HashMap<SubmissionKey, Weak<tokio::sync::Mutex<()>>>;
type CancelledSubmissionMap = HashMap<SubmissionKey, Vec<Weak<Connection>>>;

#[derive(Default)]
pub(super) struct UiPresence {
    leaves: HashSet<String>,
    disposing: HashSet<String>,
}

pub(crate) struct ConnectionHub {
    pub(super) parts: Arc<dim_agent_runtime::PartRegistry>,
    config: Arc<ServerConfig>,
    pub(crate) control: Arc<ProcessActivity>,
    pub(crate) ctx: Ctx,
    pub(super) connections: Mutex<HashMap<String, Weak<Connection>>>,
    admission: Mutex<ShutdownAdmission>,
    pub(crate) tasks: TaskTracker,
    pub(crate) shutdown_requests: TaskTracker,
    pub(crate) replies: TaskTracker,
    pub(super) closing: CancellationToken,
    pub(super) rpc: RwLock<Option<Arc<RpcService>>>,
    pub(crate) web: crate::web::entry::WebEntry,
    pub(crate) uploads: tokio::sync::Semaphore,
    staging: tokio::sync::OnceCell<Arc<UploadStaging>>,
    pub(crate) ui: Arc<crate::ui::host::UiHost>,
    ui_presence: Mutex<UiPresence>,
    submission_gates: Mutex<SubmissionGateMap>,
    cancelled_submissions: Mutex<CancelledSubmissionMap>,
    #[cfg(feature = "testing")]
    follow_hold: Mutex<Option<Arc<crate::FollowHold>>>,
    #[cfg(feature = "testing")]
    branches_hold: Mutex<Option<Arc<crate::BranchesHold>>>,
    #[cfg(feature = "testing")]
    attach_check_hold: Mutex<Option<Arc<crate::AttachCheckHold>>>,
    #[cfg(feature = "testing")]
    attach_registration_hold: Mutex<Option<Arc<crate::AttachRegistrationHold>>>,
    #[cfg(feature = "testing")]
    attach_publish_hold: Mutex<Option<Arc<crate::AttachPublishHold>>>,
    #[cfg(feature = "testing")]
    fail_attach_before_registration: std::sync::atomic::AtomicBool,
}
pub(super) const DEFAULT_DRAIN_TIMEOUT: Duration = Duration::from_secs(30);
pub(super) const DRAIN_POLL_INTERVAL: Duration = Duration::from_millis(25);

pub(super) fn daemon_draining_error() -> RpcError {
    RpcError::app(-32000, "daemon_draining", "Server is draining for shutdown")
}

pub(crate) struct DrainControl {
    requester: String,
    pub(super) wake: CancellationToken,
    pub(super) aborted: AtomicBool,
}

#[derive(Default)]
pub(crate) enum ShutdownAdmission {
    #[default]
    Open,
    Draining(Arc<DrainControl>),
    ClosingForIdle,
    ClosingForDrain,
}
#[derive(Clone, Copy, Debug)]
pub(crate) struct IdleBusy {
    pub connections: usize,
    pub attached_sessions: usize,
    pub running: usize,
}
#[derive(Clone, Copy, Debug)]
pub(crate) enum IdleRefusal {
    AlreadyRequested,
    Busy(IdleBusy),
    ProcessWork,
}
impl ConnectionHub {
    pub(crate) fn accept(
        self: &Arc<Self>,
        reader: Reader,
        writer: Writer,
        entry: Entry,
        closing: CancellationToken,
    ) -> tokio::task::JoinHandle<()> {
        #[cfg(feature = "testing")]
        let writer = match (self.config.write_failure, writer) {
            (Some(kind), Writer::Local(_)) => Writer::Failing(kind),
            (_, writer) => writer,
        };
        let (connection, outbound) = Connection::new(self.clone(), entry, closing);
        self.tasks.spawn(connection.run(reader, writer, outbound))
    }

    pub(crate) fn attached(&self, connection_id: &str, session_id: &str) -> bool {
        self.connection(connection_id)
            .is_some_and(|connection| connection.is_attached(session_id))
    }

    pub(crate) fn write(&self, connection_id: &str, notification: Notification) -> bool {
        let Some(connection) = self.connection(connection_id) else {
            return false;
        };
        connection
            .sender
            .send(Outbound::notice(notification), false)
            .is_ok()
    }

    pub(crate) fn counts(&self, entry: Entry) -> usize {
        self.entry_connections(entry).len()
    }

    pub(crate) fn set_leaf_connection(&self, connection_id: &str, leaf: bool) {
        let mut presence = self.ui_presence.lock().expect("ui presence");
        if leaf {
            presence.leaves.insert(connection_id.to_owned());
        } else {
            presence.leaves.remove(connection_id);
        }
    }

    pub(crate) fn set_disposing(&self, connection_id: &str, disposing: bool) {
        let mut presence = self.ui_presence.lock().expect("ui presence");
        if disposing {
            presence.disposing.insert(connection_id.to_owned());
        } else {
            presence.disposing.remove(connection_id);
        }
    }

    pub(super) fn clear_ui_presence(&self, connection_id: &str) {
        let mut presence = self.ui_presence.lock().expect("ui presence");
        presence.leaves.remove(connection_id);
        presence.disposing.remove(connection_id);
    }

    pub(super) fn new(
        config: Arc<ServerConfig>,
        control: Arc<ProcessActivity>,
        ctx: Ctx,
        ui: Arc<crate::ui::host::UiHost>,
        parts: Arc<dim_agent_runtime::PartRegistry>,
    ) -> Self {
        Self {
            parts,
            web: crate::web::entry::WebEntry::new(config.web_assets.clone()),
            ui,
            ui_presence: Mutex::new(UiPresence::default()),
            submission_gates: Mutex::new(HashMap::new()),
            cancelled_submissions: Mutex::new(HashMap::new()),
            connections: Mutex::new(HashMap::new()),
            admission: Mutex::new(ShutdownAdmission::Open),
            uploads: tokio::sync::Semaphore::new(4),
            staging: Default::default(),
            tasks: TaskTracker::new(),
            shutdown_requests: TaskTracker::new(),
            replies: TaskTracker::new(),
            closing: CancellationToken::new(),
            rpc: RwLock::new(None),
            control,
            ctx,
            config,
            #[cfg(feature = "testing")]
            follow_hold: Mutex::new(None),
            #[cfg(feature = "testing")]
            branches_hold: Mutex::new(None),
            #[cfg(feature = "testing")]
            attach_check_hold: Mutex::new(None),
            #[cfg(feature = "testing")]
            attach_registration_hold: Mutex::new(None),
            #[cfg(feature = "testing")]
            attach_publish_hold: Mutex::new(None),
            #[cfg(feature = "testing")]
            fail_attach_before_registration: std::sync::atomic::AtomicBool::new(false),
        }
    }
    pub(crate) async fn upload_staging(&self) -> Result<&Arc<UploadStaging>, RpcError> {
        self.staging
            .get_or_try_init(|| async {
                let database = self.config.database_path.clone();
                tokio::task::spawn_blocking(move || UploadStaging::open(database).map(Arc::new))
                    .await
                    .map_err(|_| RpcError::interrupted())?
            })
            .await
    }
    pub(crate) fn config(&self) -> &ServerConfig {
        &self.config
    }
    pub(crate) fn with_rpc<R>(&self, f: impl FnOnce(&Arc<RpcService>) -> R) -> Result<R, RpcError> {
        let handler = self.rpc.read().expect("inbound handler");
        let rpc = handler.as_ref().ok_or_else(RpcError::reloading)?;
        Ok(f(rpc))
    }
    pub(super) fn register(&self, rpc: Arc<RpcService>) {
        let mut handler = self.rpc.write().expect("inbound handler");
        for connection in self
            .connections
            .lock()
            .expect("connection index")
            .values()
            .filter_map(Weak::upgrade)
        {
            if connection
                .instance
                .get()
                .is_some_and(|instance| *instance != rpc.index.server_instance_id())
            {
                connection.close.record(CloseReason::ServerInstanceChanged);
                connection.closed.cancel();
            }
        }
        *handler = Some(rpc);
    }
    pub(crate) fn take_rpc(&self) -> Option<Arc<RpcService>> {
        self.rpc.write().expect("inbound handler").take()
    }
    pub(super) fn entry_connections(&self, entry: Entry) -> Vec<Arc<Connection>> {
        self.connections
            .lock()
            .expect("connection index")
            .values()
            .filter_map(Weak::upgrade)
            .filter(|connection| connection.entry == entry)
            .collect()
    }
    pub(crate) fn broadcast_archive_changed(
        &self,
        session_id: &str,
        session_version: Option<u32>,
        archived_at: Option<u64>,
    ) {
        let Some(min_version) = session_version.map(|version| version.max(3)) else {
            return;
        };
        let protected = self.config().protected_profile();
        let connections: Vec<Arc<Connection>> = self
            .connections
            .lock()
            .expect("connection index")
            .values()
            .filter_map(Weak::upgrade)
            .collect();
        for connection in connections {
            if connection
                .version
                .get()
                .is_none_or(|&version| version < min_version)
            {
                continue;
            }
            if connection.entry == Entry::Bare && protected {
                continue;
            }
            let _ = connection.sender.send(
                Outbound::notice(Notification::ArchiveChanged(SessionArchiveChanged {
                    session_id: session_id.to_owned(),
                    archived_at,
                })),
                false,
            );
        }
    }
    pub(super) fn connection(&self, id: &str) -> Option<Arc<Connection>> {
        self.connections
            .lock()
            .expect("connection index")
            .get(id)
            .and_then(Weak::upgrade)
    }
    pub(crate) fn closing(&self) -> CancellationToken {
        self.closing.clone()
    }
    pub(super) fn count(&self) -> usize {
        self.connections.lock().expect("connection index").len()
    }
    pub(crate) fn close_for_idle(
        &self,
        requester: &str,
        running: usize,
    ) -> std::result::Result<(), IdleRefusal> {
        let mut admission = self.admission.lock().expect("admission");
        if !matches!(*admission, ShutdownAdmission::Open)
            || crate::connection::control::is_shutdown_requested(&self.control)
        {
            return Err(IdleRefusal::AlreadyRequested);
        }
        let connections = self
            .connections
            .lock()
            .expect("connection index")
            .keys()
            .filter(|id| id.as_str() != requester)
            .count();
        let attached_sessions = {
            let connections = self.connections.lock().expect("connection index");
            let mut sessions = std::collections::HashSet::new();
            for connection in connections.values() {
                let Some(connection) = connection.upgrade() else {
                    continue;
                };
                sessions.extend(
                    connection
                        .attachments
                        .lock()
                        .expect("attachments")
                        .keys()
                        .cloned(),
                );
            }
            sessions.len()
        };
        if connections > 0 || attached_sessions > 0 || running > 0 {
            return Err(IdleRefusal::Busy(IdleBusy {
                connections,
                attached_sessions,
                running,
            }));
        }
        if !crate::connection::control::try_pause(&self.control) {
            return Err(IdleRefusal::ProcessWork);
        }
        *admission = ShutdownAdmission::ClosingForIdle;
        Ok(())
    }
    pub(crate) fn begin_drain(
        &self,
        requester: &str,
        index: &AgentIndex,
        connection_closed: &CancellationToken,
    ) -> Option<Arc<DrainControl>> {
        let mut admission = self.admission.lock().expect("admission");
        if !matches!(*admission, ShutdownAdmission::Open)
            || crate::connection::control::is_shutdown_requested(&self.control)
            || connection_closed.is_cancelled()
        {
            return None;
        }
        index.begin_drain();
        let drain = Arc::new(DrainControl {
            requester: requester.to_owned(),
            wake: CancellationToken::new(),
            aborted: AtomicBool::new(false),
        });
        *admission = ShutdownAdmission::Draining(drain.clone());
        Some(drain)
    }
    pub(crate) fn cancel_drain(&self) {
        let admission = self.admission.lock().expect("admission");
        if let ShutdownAdmission::Draining(drain) = &*admission {
            drain.wake.cancel();
        }
    }
    pub(crate) fn abort_drain_on_close(&self, requester: &str) -> bool {
        let mut admission = self.admission.lock().expect("admission");
        let abort = matches!(
            &*admission,
            ShutdownAdmission::Draining(drain)
                if drain.requester == requester
                    && !self.closing.is_cancelled()
                    && !crate::connection::control::is_shutdown_requested(&self.control)
        );
        if !abort {
            return false;
        }
        if let ShutdownAdmission::Draining(drain) = &*admission {
            drain.aborted.store(true, Ordering::Release);
            drain.wake.cancel();
        }
        if let Some(index) = self.ctx.get::<AgentIndex>() {
            index.abort_drain();
        }
        *admission = ShutdownAdmission::Open;
        true
    }
    pub(crate) fn finish_drain(
        &self,
        drain: &Arc<DrainControl>,
        index: &AgentIndex,
        connection_closed: &CancellationToken,
    ) -> bool {
        let mut admission = self.admission.lock().expect("admission");
        if drain.aborted.load(Ordering::Acquire) {
            return false;
        }
        if connection_closed.is_cancelled()
            && !self.closing.is_cancelled()
            && !crate::connection::control::is_shutdown_requested(&self.control)
            && !drain.wake.is_cancelled()
        {
            drain.aborted.store(true, Ordering::Release);
            if matches!(
                &*admission,
                ShutdownAdmission::Draining(current) if Arc::ptr_eq(current, drain)
            ) {
                index.abort_drain();
                *admission = ShutdownAdmission::Open;
            }
            return false;
        }
        if matches!(
            &*admission,
            ShutdownAdmission::Draining(current) if Arc::ptr_eq(current, drain)
        ) {
            *admission = ShutdownAdmission::ClosingForDrain;
        }
        crate::connection::control::request_shutdown(&self.control, false);
        true
    }
    pub(crate) fn is_draining(&self) -> bool {
        matches!(
            *self.admission.lock().expect("admission"),
            ShutdownAdmission::Draining(_)
        )
    }
    pub(crate) fn admit(&self) -> Result<std::sync::MutexGuard<'_, ShutdownAdmission>, RpcError> {
        let admission = self.admission.lock().expect("admission");
        match *admission {
            ShutdownAdmission::Open => Ok(admission),
            ShutdownAdmission::Draining(_) => Err(daemon_draining_error()),
            ShutdownAdmission::ClosingForIdle | ShutdownAdmission::ClosingForDrain => {
                Err(RpcError::wire(-32603, "Server is shutting down"))
            }
        }
    }
    pub(super) fn attached_clients(&self, session: &str) -> usize {
        self.connections
            .lock()
            .expect("connection index")
            .values()
            .filter_map(Weak::upgrade)
            .filter(|conn| conn.is_attached(session))
            .count()
    }
    #[cfg(feature = "testing")]
    pub(crate) fn hold_next_follow(&self) -> Arc<crate::FollowHold> {
        let hold = Arc::new(crate::FollowHold::default());
        *self.follow_hold.lock().expect("follow hold") = Some(hold.clone());
        hold
    }
    #[cfg(feature = "testing")]
    pub(crate) fn take_follow_hold(&self) -> Option<Arc<crate::FollowHold>> {
        self.follow_hold.lock().expect("follow hold").take()
    }
    #[cfg(feature = "testing")]
    pub(crate) fn hold_next_branches(&self) -> Arc<crate::BranchesHold> {
        let hold = Arc::new(crate::BranchesHold::default());
        *self.branches_hold.lock().expect("branches hold") = Some(hold.clone());
        hold
    }
    #[cfg(feature = "testing")]
    pub(crate) fn take_branches_hold(&self) -> Option<Arc<crate::BranchesHold>> {
        self.branches_hold.lock().expect("branches hold").take()
    }
    #[cfg(feature = "testing")]
    pub(crate) fn hold_next_attach_check(&self) -> Arc<crate::AttachCheckHold> {
        let hold = Arc::new(crate::AttachCheckHold::default());
        *self.attach_check_hold.lock().expect("attach check hold") = Some(hold.clone());
        hold
    }
    #[cfg(feature = "testing")]
    pub(crate) fn take_attach_check_hold(&self) -> Option<Arc<crate::AttachCheckHold>> {
        self.attach_check_hold
            .lock()
            .expect("attach check hold")
            .take()
    }
    #[cfg(feature = "testing")]
    pub(crate) fn hold_next_attach_registration(&self) -> Arc<crate::AttachRegistrationHold> {
        let hold = Arc::new(crate::AttachRegistrationHold::default());
        *self
            .attach_registration_hold
            .lock()
            .expect("attach registration hold") = Some(hold.clone());
        hold
    }
    #[cfg(feature = "testing")]
    pub(crate) fn take_attach_registration_hold(
        &self,
    ) -> Option<Arc<crate::AttachRegistrationHold>> {
        self.attach_registration_hold
            .lock()
            .expect("attach registration hold")
            .take()
    }
    #[cfg(feature = "testing")]
    pub(crate) fn hold_next_attach_publish(
        &self,
        after_reply: bool,
    ) -> Arc<crate::AttachPublishHold> {
        let hold = Arc::new(crate::AttachPublishHold {
            after_reply,
            ..Default::default()
        });
        *self
            .attach_publish_hold
            .lock()
            .expect("attach publish hold") = Some(hold.clone());
        hold
    }
    #[cfg(feature = "testing")]
    pub(crate) fn take_attach_publish_hold(&self) -> Option<Arc<crate::AttachPublishHold>> {
        self.attach_publish_hold
            .lock()
            .expect("attach publish hold")
            .take()
    }
    #[cfg(feature = "testing")]
    pub(crate) fn fail_next_attach_before_registration(&self) {
        self.fail_attach_before_registration
            .store(true, Ordering::SeqCst);
    }
    #[cfg(feature = "testing")]
    pub(crate) fn take_attach_failure_before_registration(&self) -> bool {
        self.fail_attach_before_registration
            .swap(false, Ordering::SeqCst)
    }
    pub(crate) fn notify_clients(&self, session: &str) {
        let _ = self.ctx.emit(
            dim_agent_capabilities::agent_loop::environment_clients::ClientsChanged {
                name: dim_agent_capabilities::agent_loop::environment_clients::clients_changes(
                    session,
                ),
                session_id: session.to_owned(),
            },
        );
    }
    pub(crate) fn client_presences(
        &self,
        session: &str,
    ) -> Vec<dim_agent_capabilities::agent_loop::environment_clients::ClientPresence> {
        use dim_agent_capabilities::agent_loop::environment_clients::ClientPresence;
        let connections: Vec<_> = self
            .connections
            .lock()
            .expect("connection index")
            .values()
            .filter_map(Weak::upgrade)
            .filter(|conn| conn.is_attached(session))
            .collect();
        let presence = self.ui_presence.lock().expect("ui presence");
        connections
            .into_iter()
            .filter(|conn| !presence.disposing.contains(&conn.id))
            .map(|connection| {
                let channel = if presence.leaves.contains(&connection.id) {
                    ClientChannel::Tui
                } else {
                    connection.channel()
                };
                ClientPresence {
                    channel,
                    label: connection.label(),
                }
            })
            .collect()
    }
    pub(crate) fn has_elicitation_responder(
        &self,
        session: &str,
        mode: crate::mcp::ElicitationMode,
    ) -> bool {
        let protected = self.config().protected_profile();
        let feature = mode.feature();
        let connections: Vec<_> = self
            .connections
            .lock()
            .expect("connection index")
            .values()
            .filter_map(Weak::upgrade)
            .filter(|conn| conn.is_attached(session))
            .collect();
        let presence = self.ui_presence.lock().expect("ui presence");
        connections.into_iter().any(|conn| {
            !presence.disposing.contains(&conn.id)
                && conn.version.get().is_some_and(|&version| version >= 3)
                && conn.submission_authorization.get().is_none()
                && !(conn.entry == Entry::Bare && protected)
                && conn.offers(feature)
        })
    }
    pub(super) fn submission_gate(
        &self,
        session_id: &str,
        submission_id: &str,
    ) -> Arc<tokio::sync::Mutex<()>> {
        let mut gates = self.submission_gates.lock().expect("submission gates");
        gates.retain(|_, weak| weak.strong_count() > 0);
        let key = (session_id.to_owned(), submission_id.to_owned());
        if let Some(existing) = gates.get(&key).and_then(Weak::upgrade) {
            return existing;
        }
        let gate = Arc::new(tokio::sync::Mutex::new(()));
        gates.insert(key, Arc::downgrade(&gate));
        gate
    }

    pub(super) fn register_cancelled_submission(
        &self,
        connection: &Arc<Connection>,
        key: (String, String),
        evicted: Option<(String, String)>,
    ) {
        let mut index = self
            .cancelled_submissions
            .lock()
            .expect("cancelled submissions");
        let weak = Arc::downgrade(connection);
        if let Some(evicted) = evicted
            && let Some(owners) = index.get_mut(&evicted)
        {
            owners.retain(|owner| owner.strong_count() > 0 && !Weak::ptr_eq(owner, &weak));
            if owners.is_empty() {
                index.remove(&evicted);
            }
        }
        let owners = index.entry(key).or_default();
        owners.retain(|owner| owner.strong_count() > 0);
        if !owners.iter().any(|owner| Weak::ptr_eq(owner, &weak)) {
            owners.push(weak);
        }
    }

    pub(super) fn prune_cancelled_submissions(&self, keys: &[(String, String)]) {
        let mut index = self
            .cancelled_submissions
            .lock()
            .expect("cancelled submissions");
        for key in keys {
            if let Some(owners) = index.get_mut(key) {
                owners.retain(|owner| owner.strong_count() > 0);
                if owners.is_empty() {
                    index.remove(key);
                }
            }
        }
    }

    pub(super) fn is_submission_cancelled(&self, session_id: &str, submission_id: &str) -> bool {
        let key = (session_id.to_owned(), submission_id.to_owned());
        let owners: Vec<Arc<Connection>> = {
            let mut index = self
                .cancelled_submissions
                .lock()
                .expect("cancelled submissions");
            let Some(entries) = index.get_mut(&key) else {
                return false;
            };
            let mut live = Vec::with_capacity(entries.len());
            entries.retain(|weak| match weak.upgrade() {
                Some(connection) => {
                    live.push(connection);
                    true
                }
                None => false,
            });
            if entries.is_empty() {
                index.remove(&key);
            }
            live
        };
        owners
            .iter()
            .any(|owner| owner.has_cancelled_submission(&key))
    }

    pub(super) fn clear_session_cancellations(&self, session_id: &str) {
        let connections: Vec<Arc<Connection>> = self
            .connections
            .lock()
            .expect("connection index")
            .values()
            .filter_map(Weak::upgrade)
            .collect();
        for connection in &connections {
            connection.clear_session_cancellations(session_id);
        }
        self.cancelled_submissions
            .lock()
            .expect("cancelled submissions")
            .retain(|(session, _), _| session != session_id);
    }

    pub(crate) async fn close(&self) {
        self.closing.cancel();
        self.tasks.close();
        self.tasks.wait().await;
    }
}
