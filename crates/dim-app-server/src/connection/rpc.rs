use super::*;

pub(crate) struct RpcService {
    pub(crate) index: Arc<AgentIndex>,
    pub(super) ctx: Ctx,
    pub(crate) management: Arc<crate::methods::ManagementMethods>,
    pub(crate) loader: rutis_loader::Loader,
    pub(crate) stopping: CancellationToken,
    pub(crate) control: Arc<ProcessActivity>,
    pub(crate) config: Arc<ServerConfig>,
    pub(crate) callers: Arc<Callers>,
    pub(crate) mcp: Option<()>,
    pub(crate) commands: TaskTracker,
    pub(crate) unloading: CancellationToken,
}

impl From<dim_agent_types::ModelConfiguration> for ModelConfigurationView {
    fn from(configuration: dim_agent_types::ModelConfiguration) -> Self {
        crate::agents::configured_selection(configuration).into()
    }
}

fn external_model_preferences(
    config: Option<&dim_agent_types::ModelConfig>,
) -> Option<dim_agent_types::ModelPreferences> {
    let effort = config?.reasoning.as_ref()?.effort.clone()?;
    Some(dim_agent_types::ModelPreferences {
        reasoning_effort: Some(effort),
        service_tier: None,
    })
}

impl From<dim_agent_types::ModelSelection> for ModelConfigurationView {
    fn from(selection: dim_agent_types::ModelSelection) -> Self {
        let metadata = selection.metadata.as_ref();
        let startup = metadata.and_then(|metadata| metadata.startup.as_ref());
        Self {
            model: dim_agent_types::ModelId {
                provider_id: selection.provider_id,
                model_id: selection.model_id,
            },
            catalog_provider_id: crate::provider::scoped_routes::logical_provider(metadata)
                .map(str::to_owned),
            capability_snapshot: selection.capability_snapshot.map(Box::new),
            model_preferences: crate::provider::adopted_selection_preferences(
                selection.config.as_ref(),
                metadata,
            ),
            auto_compact_window: startup.and_then(|startup| startup.auto_compact_window),
            auto_compact_window_explicit: startup
                .is_some_and(|startup| startup.auto_compact_window_explicit),
        }
    }
}

impl ModelConfigurationView {
    pub(super) fn fill_from_catalog(&mut self, selection: dim_agent_types::ModelSelection) {
        if self.capability_snapshot.is_none()
            && selection.provider_id == self.model.provider_id
            && selection.model_id == self.model.model_id
        {
            self.capability_snapshot = selection.capability_snapshot.map(Box::new);
            if self.model_preferences.is_none() {
                self.model_preferences = crate::provider::adopted_selection_preferences(
                    selection.config.as_ref(),
                    selection.metadata.as_ref(),
                );
            }
        }
    }
}

impl ModelPreviewResult {
    fn selection(
        agent_id: Option<String>,
        view: ModelConfigurationView,
        permission_policy: dim_agent_types::PermissionPolicy,
        auto_compact_window_elevation: Option<crate::provider::AutoCompactWindowElevation>,
    ) -> Self {
        Self {
            agent_id,
            permission_policy,
            model: view.model,
            capability_snapshot: view.capability_snapshot,
            model_preferences: view.model_preferences,
            auto_compact_window_elevation,
        }
    }
}

impl Connection {
    async fn stop(
        self: &Arc<Self>,
        rpc: &RpcService,
        params: Stop,
        delivery: Option<Arc<subscription::Delivery>>,
    ) -> Result<Reply, RpcError> {
        use dim_agent_capabilities::agent_loop::{AgentLoop, LoopOperationError};

        let session = self.session(rpc, &params.session_id)?;
        if let Some(submission_id) = params.submission_id {
            return self
                .stop_submission(
                    rpc,
                    &session,
                    &params.session_id,
                    params.branch_id,
                    submission_id,
                    params.reason,
                    delivery,
                )
                .await;
        }
        let branch = match params.branch_id {
            Some(branch) => branch,
            None => self.unnamed_branch(&session)?,
        };
        let tree = crate::agents::session_tree::tree(&session)?;
        if let Some(head) =
            dim_agent_capabilities::timeline_tree::read::unstarted_head(&tree, &branch)
        {
            return if params.turn_id.is_some() {
                Ok(Reply::StopTurn(StopTurnResult {
                    stopped: false,
                    outcome: None,
                    sequence: None,
                }))
            } else {
                self.barrier(head, delivery, &rpc.unloading).await
            };
        }
        let line = session.ensure_line(&branch).await?;
        let reason = params
            .reason
            .unwrap_or_else(|| "User interrupted the run.".into());
        let Some(turn_id) = params.turn_id else {
            let sequence = line.context().stop(reason).await.map_err(|error| {
                tracing::error!(%error, session_id=%params.session_id, "Session stop failed");
                RpcError::from(error)
            })?;
            return self.barrier(sequence, delivery, &rpc.unloading).await;
        };
        let interrupt = line
            .service::<AgentLoop>()?
            .stop_turn(turn_id.clone(), reason)
            .map_err(|error| match error {
                LoopOperationError::Closed { .. } => RpcError::closed(),
                LoopOperationError::Reloading { .. } => RpcError::reloading(),
                LoopOperationError::Commit { .. } => {
                    tracing::error!(%error, session_id=%params.session_id, "Turn stop failed");
                    RpcError::wire(-32603, "Session operation failed")
                }
            })?;
        let sequence = match interrupt {
            Some(interrupt) => {
                let sequence = line.wait_turn_stopped(&turn_id, interrupt).await?;
                self.barrier(sequence, delivery, &rpc.unloading).await?;
                Some(sequence)
            }
            None => None,
        };
        Ok(Reply::StopTurn(StopTurnResult {
            stopped: sequence.is_some(),
            outcome: None,
            sequence,
        }))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "stop_submission carries the validated RPC request fields"
    )]
    async fn stop_submission(
        self: &Arc<Self>,
        rpc: &RpcService,
        session: &Session,
        session_id: &str,
        branch_id: Option<String>,
        submission_id: String,
        reason: Option<String>,
        delivery: Option<Arc<subscription::Delivery>>,
    ) -> Result<Reply, RpcError> {
        use dim_agent_capabilities::agent_loop::{SubmissionStopOutcome, stop_submission};
        use dim_agent_capabilities::timeline_tree::read::SubmissionMatch;

        enum FoundSubmission {
            Branch {
                branch: String,
                input_id: String,
                sequence: u64,
            },
            Session(SubmissionMatch),
        }

        let reply = |outcome: StopSubmissionOutcome, sequence: Option<u64>| {
            Ok(Reply::StopTurn(StopTurnResult {
                stopped: outcome != StopSubmissionOutcome::None,
                outcome: Some(outcome),
                sequence,
            }))
        };
        let none = || reply(StopSubmissionOutcome::None, None);

        if let Some(branch) = branch_id.as_deref() {
            session.ensure_line(branch).await?;
        }
        let found = {
            let gate = self.hub.submission_gate(session_id, &submission_id);
            let _guard = gate.lock().await;
            let found = match branch_id.as_deref() {
                Some(branch) => {
                    let line = session.line(branch)?;
                    line.context()
                        .lookup(submission_id.clone())
                        .await?
                        .map(|event| FoundSubmission::Branch {
                            branch: branch.to_owned(),
                            input_id: event.id.clone(),
                            sequence: event.sequence,
                        })
                }
                None => {
                    let tree = crate::agents::session_tree::tree(session)?;
                    dim_agent_capabilities::timeline_tree::read::submission(
                        &tree,
                        &submission_id,
                        None,
                    )
                    .await?
                    .map(FoundSubmission::Session)
                }
            };
            let Some(found) = found else {
                self.record_cancelled_submission(session_id, &submission_id);
                return reply(StopSubmissionOutcome::Refused, None);
            };
            found
        };

        let (branch, input_id, input_seq) = match found {
            FoundSubmission::Branch {
                branch,
                input_id,
                sequence,
            } => (branch, input_id, sequence),
            FoundSubmission::Session(matched) => {
                let row = matched.published().await?;
                (
                    row.position.branch_id,
                    row.event.id.clone(),
                    row.position.sequence,
                )
            }
        };
        let line = match session.ensure_line(&branch).await.map_err(RpcError::from) {
            Ok(line) => line,
            Err(_) if ended_head(session, &branch).unwrap_or(None).is_some() => return none(),
            Err(error) => return Err(error),
        };
        let tree = crate::agents::session_tree::tree(session)?;
        let outcome = match stop_submission(&line, &tree, &input_id, input_seq, reason).await {
            Ok(outcome) => outcome,
            Err(AgentError::BranchEnded(_)) => return none(),
            Err(AgentError::Closed(_))
                if ended_head(session, &branch).unwrap_or(None).is_some() =>
            {
                return none();
            }
            Err(error) => return Err(RpcError::from(error)),
        };
        match outcome {
            SubmissionStopOutcome::Withdrawn { sequence } => {
                self.barrier(sequence, delivery, &rpc.unloading).await?;
                reply(StopSubmissionOutcome::Withdrawn, Some(sequence))
            }
            SubmissionStopOutcome::TurnStopped { sequence } => {
                self.barrier(sequence, delivery, &rpc.unloading).await?;
                reply(StopSubmissionOutcome::TurnStopped, Some(sequence))
            }
            SubmissionStopOutcome::None => none(),
        }
    }
}

impl RpcService {
    pub(super) fn supports_submission(
        &self,
        auth: &crate::provider::managed_provider::ExecutionAuthorization,
    ) -> bool {
        !auth.read_only
            && self.config.session_execution
            && self.config.product_home.is_some()
            && self
                .ctx
                .get_at(&crate::provider::managed_provider::owner_key())
                .is_some_and(|owner| {
                    owner.supports_execution_authorization(&auth.provider_id, &self.stopping)
                })
    }

    pub(crate) fn request(self: &Arc<Self>, connection: &Arc<Connection>, request: Request) {
        let id = request.id.clone();
        let admitted = (|| -> Result<(), RpcError> {
            if connection.closed.is_cancelled()
                || connection.instance.get().map(String::as_str)
                    != Some(self.index.server_instance_id())
            {
                return Err(RpcError::reloading());
            }
            let guard = connection.admit(&request)?;
            connection.require_bound_access(self, request.bound_access)?;
            connection.admit_entry(self, &request.call)?;
            let this = connection.clone();
            let Request { id, call, .. } = request;
            if let Call::Contributed { method, params } = call {
                if connection.protocol_version() >= 3 && session_candidate(self, &method, &params) {
                    if self.stopping.is_cancelled() {
                        return Err(RpcError::reloading());
                    }
                    let rpc = self.clone();
                    let hub_ctx = this.hub.ctx.clone();
                    let progress = this.progress(&id, &method);
                    let sink = CallSink::new(&this, &rpc.unloading);
                    let site = CallSite {
                        connection: sink.clone(),
                        direct: sink.direct(),
                        callers: rpc.callers.clone(),
                        closed: this.closed.clone(),
                    };
                    let err_this = this.clone();
                    let err_id = id.clone();
                    let control = rpc.control.clone();
                    rpc.commands.clone().spawn(async move {
                        let kept = ProcessActivity::keep_typed(&control, &hub_ctx, || async move {
                            match this
                                .session_method(&rpc, method, params, site, progress)
                                .await
                            {
                                Ok(SessionAnswer::Stored(value)) => {
                                    let reply = Outbound::result(id, Ok(Reply::Contributed(value)));
                                    let _ = this.sender.send(reply, false);
                                }
                                Ok(SessionAnswer::Accepted(accepted, usage)) => {
                                    this.answer(id, guard, accepted, sink).await;
                                    drop(usage);
                                }
                                Err(error) => {
                                    let _ =
                                        this.sender.send(Outbound::result(id, Err(error)), false);
                                }
                            }
                        })
                        .await;
                        if kept.is_err() {
                            let _ = err_this
                                .sender
                                .send(Outbound::result(err_id, Err(RpcError::reloading())), false);
                        }
                    });
                    return Ok(());
                }
                if connection.protocol_version() < 3 || connection.entry == Entry::Bare {
                    return Err(RpcError::app(
                        -32601,
                        "unknown_method",
                        "Management method is unavailable",
                    ));
                }
                if self.stopping.is_cancelled() {
                    return Err(RpcError::reloading());
                }
                if connection.hub.is_draining()
                    && dim_agent_capabilities::methods::is_mutating(&self.management, &method)
                {
                    return Err(daemon_draining_error());
                }
                let rpc = self.clone();
                let hub_ctx = this.hub.ctx.clone();
                let progress = this.progress(&id, &method);
                let sink = CallSink::new(&this, &rpc.unloading);
                let site = CallSite {
                    connection: sink.clone(),
                    direct: sink.direct(),
                    callers: rpc.callers.clone(),
                    closed: this.closed.clone(),
                };
                let err_this = this.clone();
                let err_id = id.clone();
                let control = rpc.control.clone();
                rpc.commands.clone().spawn(async move {
                    let kept = ProcessActivity::keep_typed(&control, &hub_ctx, || async move {
                        match crate::methods::ManagementMethods::call(
                            &rpc.management,
                            method,
                            params,
                            Some(site),
                            rpc.unloading.clone(),
                            progress,
                        ) {
                            Ok(accepted) => {
                                this.answer(id, guard, accepted, sink).await;
                            }
                            Err(error) => {
                                let _ = this.sender.send(Outbound::result(id, Err(error)), false);
                            }
                        }
                    })
                    .await;
                    if kept.is_err() {
                        let _ = err_this
                            .sender
                            .send(Outbound::result(err_id, Err(RpcError::reloading())), false);
                    }
                });
                return Ok(());
            }
            let rpc = self.clone();
            if matches!(call, Call::Shutdown(_)) {
                let shutdown = connection.hub.shutdown_requests.token();
                rpc.commands.clone().spawn(async move {
                    let _guard = guard;
                    let _shutdown = shutdown;
                    let result = rpc.handle(&this, id.clone(), call).await;
                    if let Some(result) = result {
                        let _ = this.sender.send(Outbound::result(id, result), false);
                    }
                });
                return Ok(());
            }
            let hub_ctx = this.hub.ctx.clone();
            let err_this = this.clone();
            let err_id = id.clone();
            let control = rpc.control.clone();
            rpc.commands.clone().spawn(async move {
                let kept = ProcessActivity::keep_typed(&control, &hub_ctx, || async move {
                    let _guard = guard;
                    let result = rpc.handle(&this, id.clone(), call).await;
                    if let Some(result) = result {
                        let _ = this.sender.send(Outbound::result(id, result), false);
                    }
                })
                .await;
                if kept.is_err() {
                    let _ = err_this
                        .sender
                        .send(Outbound::result(err_id, Err(RpcError::reloading())), false);
                }
            });
            Ok(())
        })();
        if let Err(error) = admitted {
            let _ = connection
                .sender
                .send(Outbound::result(id, Err(error)), false);
        }
    }

    pub(super) async fn authorize_stored_version(
        &self,
        connection: &Connection,
        session_id: &str,
    ) -> Result<Option<u32>, RpcError> {
        let session_version =
            self.index
                .resolved_version_of(session_id)
                .await
                .map_err(|error| {
                    tracing::error!(%error, %session_id, "Session version lookup failed");
                    RpcError::from(error)
                })?;
        connection.authorize_recorded_version(self, session_id, session_version)?;
        Ok(session_version)
    }
    pub(super) async fn handle(
        self: &Arc<Self>,
        connection: &Arc<Connection>,
        id: RequestId,
        call: Call,
    ) -> Option<Result<Reply, RpcError>> {
        let admission_error = |error: RpcError| match &call {
            Call::Attach(_)
            | Call::SessionMethods(_)
            | Call::History(_)
            | Call::HistoryStatic(_)
            | Call::HistoryDisplay(..)
            | Call::HistoryDetail(_)
            | Call::Export(_) => error.for_failed_read(),
            _ => error,
        };
        if let Err(error) = connection.validate_call(self, &call) {
            return Some(Err(admission_error(error)));
        }
        if call.is_web_entry() {
            return Some(connection.web(call).await);
        }
        if call.is_ui_host() {
            return Some(connection.ui(call).await);
        }
        let session_id = match &call {
            Call::Submit(p) => Some(&p.session_id),
            Call::InputLookup(p) => Some(&p.session_id),
            Call::History(p) | Call::HistoryDisplay(p, ..) => Some(&p.session_id),
            Call::HistoryDetail(p) => Some(&p.session_id),
            Call::Branches(p) => Some(&p.session_id),
            Call::BranchGet(p) => Some(&p.session_id),
            Call::BranchRename(p) => Some(&p.session_id),
            Call::ModelGet(p) => Some(&p.session_id),
            Call::Keys(p) => Some(&p.session_id),
            Call::Stop(p) => Some(&p.session_id),
            Call::Idle(p) => Some(&p.session_id),
            Call::ApprovalRespond(p) => Some(&p.session_id),
            Call::PermissionGet(p) | Call::SessionSkills(p) => Some(&p.session_id),
            Call::PromptRefresh(p) => Some(&p.session_id),
            Call::HostConfigGet(p) => Some(&p.session_id),
            Call::HostConfigUpdate(p) => Some(&p.session_id),
            Call::BasePromptGet(p) | Call::BasePromptRefresh(p) => Some(&p.session_id),
            Call::PermissionUpdate(p) => Some(&p.session_id),
            Call::ExecStop(p) => Some(&p.session_id),
            Call::ModelUpdate(p) => Some(&p.session_id),
            Call::SessionMcp(p) | Call::McpRefresh(p) => Some(&p.session_id),
            Call::McpAppWidget(p) => Some(&p.session_id),
            Call::McpAppCall(p) => Some(&p.session_id),
            Call::Attach(p) => Some(&p.session_id),
            Call::BranchCreate(p) => Some(&p.session_id),
            Call::BranchReplace(p) => Some(&p.session_id),
            Call::BranchEnd(p) => Some(&p.session_id),
            Call::BranchSetDefault(p) => Some(&p.session_id),
            Call::SessionMethods(p) => Some(&p.session_id),
            Call::Close(p) if self.index.session_available(&p.session_id) => Some(&p.session_id),
            _ => None,
        };
        let expected_cwd = match &call {
            Call::Attach(p) => match p.expected_cwd.as_deref() {
                Some(cwd) => match crate::protocol::canonical_cwd(cwd).await {
                    Ok(cwd) => Some(cwd),
                    Err(error) => return Some(Err(error)),
                },
                None => None,
            },
            _ => None,
        };
        let usage = if let Some(session_id) = session_id {
            let timing = match &call {
                Call::Attach(_) => tracing::trace_span!(
                    target: "dim_app_server::startup_timing", parent: None, "session.attach.acquire"
                ),
                Call::History(_) | Call::HistoryDisplay(..) => tracing::trace_span!(
                    target: "dim_app_server::startup_timing", parent: None, "session.history.acquire"
                ),
                _ => tracing::Span::none(),
            };
            match self
                .index
                .acquire_checked(session_id, expected_cwd.as_deref())
                .instrument(timing)
                .await
            {
                Ok(usage) => Some(usage),
                Err(error) => return Some(Err(admission_error(error.into_rpc_error()))),
            }
        } else {
            None
        };
        if call.is_execution_session() {
            return Some(tokio::select! {
                biased;
                _ = self.unloading.cancelled() => Err(RpcError::interrupted()),
                result = connection.execution_session(self, usage.as_ref().expect("execution operation pins its Session"), call) => result,
            });
        }
        let delivery = match &call {
            Call::Stop(p) => Some(&p.session_id),
            Call::Idle(p) => Some(&p.session_id),
            _ => None,
        }
        .and_then(|id| {
            connection
                .attachments
                .lock()
                .expect("attachments")
                .get(id)
                .map(|a| a.delivery.clone())
        });
        Some(match call {
            Call::Hello(_) => Err(RpcError::invalid("hello has already completed")),
            Call::Ping => Ok(Reply::Ping(PingResult {
                sessions: self.index.session_count(),
                connections: connection.hub.count(),
                server_version: SERVER_VERSION,
            })),
            Call::Shutdown(params) => {
                if params.drain && params.if_idle {
                    return Some(Err(RpcError::invalid(
                        "daemon.shutdown cannot set both ifIdle and drain",
                    )));
                }
                if params.drain && params.force {
                    return Some(Err(RpcError::invalid(
                        "daemon.shutdown cannot set both force and drain",
                    )));
                }
                if params.drain_timeout_ms.is_some() && !params.drain {
                    return Some(Err(RpcError::invalid(
                        "drainTimeoutMs requires drain: true",
                    )));
                }
                if params.drain {
                    let drain = {
                        let mut reply = connection.shutdown_reply.lock().expect("shutdown reply");
                        if reply.is_some() {
                            return Some(Err(RpcError::invalid("Shutdown already requested")));
                        }
                        let Some(drain) = connection.hub.begin_drain(
                            &connection.id,
                            &self.index,
                            &connection.closed,
                        ) else {
                            return Some(Err(RpcError::invalid("Shutdown already requested")));
                        };
                        *reply = Some((id, Some(drain.clone())));
                        drain
                    };
                    let timeout = params
                        .drain_timeout_ms
                        .map(Duration::from_millis)
                        .unwrap_or(DEFAULT_DRAIN_TIMEOUT);
                    let deadline = tokio::time::Instant::now() + timeout;
                    loop {
                        if self.index.running_sessions() == 0
                            || tokio::time::Instant::now() >= deadline
                            || drain.wake.is_cancelled()
                            || connection.closed.is_cancelled()
                            || crate::connection::control::is_shutdown_requested(&self.control)
                        {
                            break;
                        }
                        let sleep_until =
                            (tokio::time::Instant::now() + DRAIN_POLL_INTERVAL).min(deadline);
                        tokio::select! {
                            biased;
                            _ = self.control.closing() => break,
                            _ = drain.wake.cancelled() => break,
                            _ = connection.closed.cancelled() => break,
                            _ = tokio::time::sleep_until(sleep_until) => {}
                        }
                    }
                    if !connection
                        .hub
                        .finish_drain(&drain, &self.index, &connection.closed)
                    {
                        *connection.shutdown_reply.lock().expect("shutdown reply") = None;
                    }
                    return None;
                }
                if params.if_idle && !params.force {
                    let running = self.index.running_sessions();
                    match connection.hub.close_for_idle(&connection.id, running) {
                        Ok(()) => {}
                        Err(IdleRefusal::AlreadyRequested) => {
                            return Some(Err(RpcError::invalid("Shutdown already requested")));
                        }
                        Err(IdleRefusal::Busy(busy)) => {
                            return Some(Err(RpcError::daemon_busy(
                                busy.connections,
                                busy.attached_sessions,
                                busy.running,
                            )));
                        }
                        Err(IdleRefusal::ProcessWork) => {
                            return Some(Err(RpcError::service(
                                "daemon_busy",
                                "The daemon has accepted process work; retry after it settles",
                            )));
                        }
                    }
                    self.index.quiesce();
                }
                if !params.force {
                    let mut reply = connection.shutdown_reply.lock().expect("shutdown reply");
                    if reply.is_some() {
                        return Some(Err(RpcError::invalid("Shutdown already requested")));
                    }
                    *reply = Some((id, None));
                    drop(reply);
                    connection.hub.cancel_drain();
                    crate::connection::control::request_shutdown(&self.control, false);
                    return None;
                }
                let ack = connection
                    .sender
                    .send(Outbound::result(id, Ok(Reply::empty())), true);
                if let Ok(Some(ack)) = ack {
                    let _ = tokio::time::timeout(self.config.write_timeout, ack).await;
                }
                connection.hub.cancel_drain();
                crate::connection::control::request_shutdown(&self.control, true);
                return None;
            }
            Call::Create(params) => Box::pin(connection.create(self, *params)).await,
            Call::ModelPreview(params) => self.preview_model(params, &connection.id).await,
            Call::AccountExpiration(params) => {
                use std::time::{Duration, SystemTime, UNIX_EPOCH};
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default();
                let remaining = Duration::from_millis(params.deadline_unix_ms)
                    .saturating_sub(now)
                    .min(Duration::from_secs(5));
                let provider = self.ctx.get::<crate::provider::ProviderService>();
                let expiration = if let Some(provider) = provider
                    && !remaining.is_zero()
                {
                    let deadline = tokio::time::Instant::now() + remaining;
                    let lookup = provider.expired_subscription(
                        params.provider_id,
                        deadline,
                        &self.unloading,
                    );
                    tokio::select! {
                        biased;
                        _ = connection.closed.cancelled() => None,
                        _ = tokio::time::sleep_until(deadline) => None,
                        result = lookup => result,
                    }
                } else {
                    None
                };
                Ok(Reply::AccountExpiration(AccountExpiration { expiration }))
            }
            Call::CatalogCancel(params) => {
                if let Some(Some(cancel)) = connection
                    .ids
                    .lock()
                    .expect("request identities")
                    .get(&params.request_id)
                {
                    cancel.cancel();
                }
                Ok(Reply::empty())
            }
            Call::Catalog(mut params) => {
                let limit = params.limit.unwrap_or(50);
                if !(1..=200).contains(&limit) {
                    return Some(Err(RpcError::invalid(
                        "catalog limit must be between 1 and 200",
                    )));
                }
                params.limit = Some(limit);
                if let Some(session_ids) = &params.session_ids
                    && session_ids.submitted() > CATALOG_SESSION_IDS_MAX
                {
                    return Some(Err(RpcError::invalid(format!(
                        "catalog sessionIds must hold at most {CATALOG_SESSION_IDS_MAX} entries"
                    ))));
                }
                let cancel = connection.ids.lock().expect("request identities")[&id]
                    .clone()
                    .expect("catalog reads have cancellation");
                match self
                    .index
                    .session_catalog(params, None, connection.protocol_version(), cancel)
                    .await
                {
                    Ok(mut page) => {
                        for summary in &mut page.sessions {
                            summary.session.attached_clients =
                                connection.hub.attached_clients(&summary.session.session_id);
                        }
                        Ok(Reply::Catalog(page))
                    }
                    Err(AgentError::InvalidInput(reason)) => Err(RpcError::invalid(reason)),
                    Err(AgentError::Cancelled(_)) => Err(RpcError::app(
                        -32000,
                        "cancelled",
                        "Session catalog read cancelled",
                    )),
                    Err(error) => Err(RpcError::from(error)),
                }
            }
            Call::AttentionList(params) => self
                .index
                .attention_page(params, connection.protocol_version())
                .map(Reply::Attention),
            Call::AttentionWatch => {
                connection.watch_attention(self);
                Ok(Reply::empty())
            }
            Call::ActiveSessions => connection.active_sessions(self).await,
            Call::WorkspaceSummaries(mut params) => {
                let limit = params.limit.unwrap_or(50);
                if !(1..=200).contains(&limit) {
                    return Some(Err(RpcError::invalid(
                        "workspace limit must be between 1 and 200",
                    )));
                }
                params.limit = Some(limit);
                let cancel = connection.ids.lock().expect("request identities")[&id]
                    .clone()
                    .expect("workspace reads have cancellation");
                match self
                    .index
                    .session_workspace_summaries(params, connection.protocol_version(), cancel)
                    .await
                {
                    Ok(page) => Ok(Reply::WorkspaceSummaries(page)),
                    Err(AgentError::InvalidInput(reason)) => Err(RpcError::invalid(reason)),
                    Err(AgentError::Cancelled(_)) => Err(RpcError::app(
                        -32000,
                        "cancelled",
                        "Workspace summary read cancelled",
                    )),
                    Err(error) => Err(RpcError::from(error)),
                }
            }
            Call::Summaries(Summaries {
                agent_id,
                include_closed,
                archived,
            }) => {
                if let Some(agent_id) = agent_id.as_deref()
                    && let Some(reason) = self.index.unavailable_agent(agent_id)
                {
                    return Some(Err(RpcError::from(AgentError::Storage(reason))));
                }
                if self.config.database_path.is_some() {
                    let cancel = connection.ids.lock().expect("request identities")[&id]
                        .clone()
                        .expect("summary reads have cancellation");
                    return Some(
                        match self
                            .index
                            .session_catalog(
                                Catalog {
                                    with_internal: true,
                                    with_acp_sessions: true,
                                    with_automation_sessions: true,
                                    include_closed,
                                    archived,
                                    ..Catalog::default()
                                },
                                agent_id,
                                connection.protocol_version(),
                                cancel,
                            )
                            .await
                        {
                            Ok(mut page) => {
                                for summary in &mut page.sessions {
                                    summary.session.attached_clients = connection
                                        .hub
                                        .attached_clients(&summary.session.session_id);
                                }
                                Ok(Reply::Summaries(page.sessions))
                            }
                            Err(AgentError::Cancelled(_)) => Err(RpcError::app(
                                -32000,
                                "cancelled",
                                "Session catalog read cancelled",
                            )),
                            Err(error) => Err(RpcError::from(error)),
                        },
                    );
                }
                let sessions = self
                    .index
                    .hosts()
                    .into_iter()
                    .filter(|host| {
                        agent_id
                            .as_ref()
                            .is_none_or(|agent| agent == &host.agent_id)
                    })
                    .flat_map(|host| {
                        let sessions = host.agent.sessions();
                        sessions.into_iter().map(move |s| (host.clone(), s))
                    })
                    .filter(|(_, session)| {
                        self.index
                            .version_of(session.id())
                            .is_some_and(|recorded| recorded <= connection.protocol_version())
                    })
                    .collect::<Vec<_>>();
                let mut summaries = Vec::with_capacity(sessions.len());
                'sessions: for (host, session) in sessions {
                    let mut attempt = 0;
                    let (mut record, preview, updated_at) = loop {
                        attempt += 1;
                        let read = match summary_record(&host, &session) {
                            Ok((record, cutoff)) => self
                                .index
                                .session_summary(session.id(), cutoff, session.created_at())
                                .await
                                .map(|(preview, updated_at)| (record, preview, updated_at)),
                            Err(error) => Err(error),
                        };
                        match read {
                            Ok(row) => break row,
                            Err(AgentError::Closed(_)) => continue 'sessions,
                            Err(AgentError::BranchEnded(_)) if attempt < SUMMARY_READ_ATTEMPTS => {}
                            Err(error) => return Some(Err(RpcError::from(error))),
                        }
                    };
                    record.attached_clients = connection.hub.attached_clients(&record.session_id);
                    if connection.protocol_version() >= 3
                        && let crate::agents::MemberLineage::LocalParent(parent) =
                            self.index.directory.lineage(&record.session_id)
                    {
                        record.parent_session_id = Some(parent);
                    }
                    record.archived_at = self.index.archived_at_in_memory(&record.session_id);
                    match archived.unwrap_or_default() {
                        ArchivedFilter::Exclude if record.archived_at.is_some() => continue,
                        ArchivedFilter::Only if record.archived_at.is_none() => continue,
                        _ => {}
                    }
                    summaries.push(SessionSummary {
                        attention: Some(crate::protocol::SessionAttention::read(&session)),
                        closed: self.index.closed(&record.session_id),
                        session: record,
                        preview,
                        updated_at,
                        source_cwd: None,
                        branches: crate::agents::session_tree::directory(&session)
                            .ok()
                            .as_ref()
                            .map(crate::protocol::BranchSummary::from_directory),
                    });
                }
                Ok(Reply::Summaries(summaries))
            }
            Call::Attach(params) => {
                return connection
                    .attach(
                        self,
                        id.clone(),
                        params,
                        usage.expect("attach pins its Session"),
                    )
                    .await
                    .err()
                    .map(Err);
            }
            Call::Detach(params) => {
                let _transition = connection.transitions.lock().await;
                let retired = connection
                    .attachments
                    .lock()
                    .expect("attachments")
                    .remove(&params.session_id);
                connection.hub.ui.detach(&connection.id, &params.session_id);
                connection.hub.notify_clients(&params.session_id);
                if let Some(retired) = retired {
                    retired.retire().await;
                }
                Ok(Reply::empty())
            }
            Call::Submit(params) => connection.submit(self, params).await,
            Call::InputLookup(params) => connection.input_lookup(self, params).await,
            Call::HistoryStatic(params) => {
                let read = connection.static_history(self, params);
                connection.static_read(self, read).await
            }
            Call::History(params) => {
                connection
                    .history(
                        self,
                        params,
                        false,
                        crate::protocol::DisplayOptions::default(),
                    )
                    .await
            }
            Call::HistoryDisplay(params, options) => {
                connection.history(self, params, true, options).await
            }
            Call::HistoryDetail(params) => tokio::select! {
                biased;
                _ = connection.closed.cancelled() => return None,
                _ = self.unloading.cancelled() => Err(RpcError::reloading()),
                result = connection.history_detail(self, params) => result,
            },
            Call::Branches(params) => connection.branches(self, params).await,
            Call::BranchGet(params) => connection.branch_get(self, params).await,
            Call::BranchRename(params) => connection.branch_rename(self, params).await,
            Call::ModelGet(params) => connection.model_get(self, params).await,
            Call::Keys(params) => connection.keys(self, params).await,
            Call::Stop(params) => connection.stop(self, params, delivery).await,
            Call::Idle(params) => match connection.session(self, &params.session_id) {
                Ok(session) => {
                    let branch = match params.branch_id {
                        Some(branch) => branch,
                        None => match connection.unnamed_branch(&session) {
                            Ok(branch) => branch,
                            Err(error) => return Some(Err(error.into())),
                        },
                    };
                    let result = tokio::select! {
                        biased;
                        _ = connection.closed.cancelled() => return None,
                        _ = self.unloading.cancelled() => Err(RpcError::reloading()),
                        result = async {
                            if ended_head(&session, &branch).unwrap_or(None).is_some() {
                                return Err(RpcError::from(
                                    dim_agent_runtime::AgentError::BranchEnded(branch.clone()),
                                ));
                            }
                            if matches!(session.line(&branch), Err(AgentError::Reloading(_))) {
                                let tree = crate::agents::session_tree::tree(&session)?;
                                return Ok(tree.line(branch)?.head);
                            }
                            let line = rpc_line(self.index.as_ref(), session.id(), &branch)?;
                            line.context().idle().await.map_err(RpcError::from)
                        } => result,
                    };
                    match result {
                        Ok(sequence) => {
                            connection
                                .barrier(sequence, delivery, &self.unloading)
                                .await
                        }
                        Err(error) => Err(error),
                    }
                }
                Err(e) => Err(e),
            },
            Call::Close(params) => {
                let result = self
                    .index
                    .close_session(&params.session_id)
                    .await
                    .map_err(|error| {
                        tracing::error!(%error, session_id=%params.session_id, "Session cleanup failed");
                        RpcError::wire(-32000, "Session cleanup failed")
                    })
                    .map(|_| Reply::empty());
                if result.is_ok()
                    && let Some(registry) =
                        self.ctx.get::<crate::environment::ExecutionEnvironments>()
                {
                    registry.teardown_owned_by(&params.session_id).await;
                }
                result
            }
            Call::Delete(params) if params.require_inactive => {
                match self.index.delete_if_inactive(&params.session_id).await {
                    Ok(DeleteOutcome::Removed(deleted)) => {
                        connection
                            .hub
                            .clear_session_cancellations(&params.session_id);
                        if let Some(registry) =
                            self.ctx.get::<crate::environment::ExecutionEnvironments>()
                        {
                            registry.teardown_owned_by(&params.session_id).await;
                        }
                        Ok(Reply::Deleted(DeleteResult { deleted }))
                    }
                    Ok(DeleteOutcome::InUse(reason)) => {
                        Err(RpcError::app(-32000, "session_active", reason))
                    }
                    Err(error) => {
                        tracing::error!(%error, session_id=%params.session_id, "Session delete failed");
                        Err(RpcError::from(error))
                    }
                }
            }
            Call::Delete(params) => {
                let result = self
                    .index
                    .delete(&params.session_id)
                    .await
                    .map(|deleted| Reply::Deleted(DeleteResult { deleted }))
                    .map_err(|error| {
                        tracing::error!(%error, session_id=%params.session_id, "Session delete failed");
                        RpcError::from(error)
                    });
                if result.is_ok() {
                    connection
                        .hub
                        .clear_session_cancellations(&params.session_id);
                    if let Some(registry) =
                        self.ctx.get::<crate::environment::ExecutionEnvironments>()
                    {
                        registry.teardown_owned_by(&params.session_id).await;
                    }
                }
                result
            }
            Call::Archive(params) => {
                #[derive(serde::Serialize)]
                #[serde(rename_all = "camelCase")]
                struct ArchiveNotice {
                    archived_at: Option<u64>,
                }
                match self
                    .authorize_stored_version(connection, &params.session_id)
                    .await
                {
                    Err(error) => Err(error),
                    Ok(session_version) => match self
                        .index
                        .archive_session(&params.session_id, params.require_inactive)
                        .await
                    {
                        Ok(crate::agents::ArchiveOutcome::Archived {
                            archived_at,
                            changed,
                        }) => {
                            if changed {
                                let data = serde_json::to_value(ArchiveNotice {
                                    archived_at: Some(archived_at),
                                })
                                .unwrap_or(serde_json::Value::Null);
                                dim_agent_capabilities::host::session_broadcast::notify(
                                    &self.ctx,
                                    &params.session_id,
                                    dim_agent_capabilities::host::session_broadcast::SessionNotice {
                                        source: "SessionStore".into(),
                                        kind: "archive".into(),
                                        data,
                                    },
                                );
                                let broadcast_version = match session_version {
                                    Some(version) => Some(version),
                                    None => self
                                        .index
                                        .resolved_version_of(&params.session_id)
                                        .await
                                        .ok()
                                        .flatten(),
                                };
                                connection.hub.broadcast_archive_changed(
                                    &params.session_id,
                                    broadcast_version,
                                    Some(archived_at),
                                );
                            }
                            Ok(Reply::Archived(SessionArchiveResult {
                                session_id: params.session_id,
                                archived_at,
                            }))
                        }
                        Ok(crate::agents::ArchiveOutcome::InUse(reason)) => {
                            Err(RpcError::app(-32000, "session_active", reason))
                        }
                        Ok(crate::agents::ArchiveOutcome::LoopReadFailed(code)) => Err(
                            RpcError::service(code, "Could not read Session loop records"),
                        ),
                        Ok(crate::agents::ArchiveOutcome::NotFound) => Err(RpcError::app(
                            -32000,
                            "session_not_found",
                            "Session does not exist",
                        )),
                        Ok(crate::agents::ArchiveOutcome::MemberRefused) => Err(RpcError::app(
                            -32000,
                            "session_invalid_input",
                            "Collaborative member Sessions cannot be archived",
                        )),
                        Err(error) => {
                            tracing::error!(%error, session_id=%params.session_id, "Session archive failed");
                            Err(RpcError::from(error))
                        }
                    },
                }
            }
            Call::Unarchive(params) => {
                #[derive(serde::Serialize)]
                #[serde(rename_all = "camelCase")]
                struct ArchiveNotice {
                    archived_at: Option<u64>,
                }
                match self
                    .authorize_stored_version(connection, &params.session_id)
                    .await
                {
                    Err(error) => Err(error),
                    Ok(session_version) => {
                        match self.index.unarchive_session(&params.session_id).await {
                            Ok(crate::agents::UnarchiveOutcome::Unarchived { changed }) => {
                                if changed {
                                    let data =
                                        serde_json::to_value(ArchiveNotice { archived_at: None })
                                            .unwrap_or(serde_json::Value::Null);
                                    let broadcast = {
                                        use dim_agent_capabilities::host::session_broadcast;
                                        session_broadcast::SessionNotice {
                                            source: "SessionStore".into(),
                                            kind: "archive".into(),
                                            data,
                                        }
                                    };
                                    dim_agent_capabilities::host::session_broadcast::notify(
                                        &self.ctx,
                                        &params.session_id,
                                        broadcast,
                                    );
                                    let broadcast_version = match session_version {
                                        Some(version) => Some(version),
                                        None => self
                                            .index
                                            .resolved_version_of(&params.session_id)
                                            .await
                                            .ok()
                                            .flatten(),
                                    };
                                    connection.hub.broadcast_archive_changed(
                                        &params.session_id,
                                        broadcast_version,
                                        None,
                                    );
                                }
                                Ok(Reply::Unarchived(SessionUnarchiveResult {
                                    session_id: params.session_id,
                                }))
                            }
                            Ok(crate::agents::UnarchiveOutcome::NotFound) => Err(RpcError::app(
                                -32000,
                                "session_not_found",
                                "Session does not exist",
                            )),
                            Ok(crate::agents::UnarchiveOutcome::MemberRefused) => {
                                Err(RpcError::app(
                                    -32000,
                                    "session_invalid_input",
                                    "Collaborative member Sessions cannot be archived",
                                ))
                            }
                            Err(error) => {
                                tracing::error!(%error, session_id=%params.session_id, "Session unarchive failed");
                                Err(RpcError::from(error))
                            }
                        }
                    }
                }
            }
            Call::Fork(params) => match self
                .index
                .fork(
                    &params.session_id,
                    params.branch_id.as_deref(),
                    params.at,
                    (
                        params.append_system_prompt,
                        (params.additional_directories, connection.closed.clone()),
                    ),
                    params.expected_config.as_ref(),
                    self.ctx
                        .get::<crate::provider::ProviderService>()
                        .as_deref()
                        .map(|provider| (provider, connection.id.as_str())),
                )
                .await
            {
                Ok(fork) => rpc_line(self.index.as_ref(), fork.id(), ROOT_BRANCH_ID)
                    .map(|line| line.sequence())
                    .map(|sequence| {
                        Reply::Fork(ForkResult {
                            session_id: fork.id().to_owned(),
                            sequence,
                        })
                    }),
                Err(error) => Err(error),
            },
            Call::ForkPoint(params) => self
                .index
                .resolve_fork_point(
                    &params.session_id,
                    &params.branch_id,
                    params.anchor.as_ref(),
                )
                .await
                .map(|at| Reply::ForkPoint(ForkPointResult { at })),
            Call::Export(params) => {
                crate::agents::portable::rpc_export(self, Some(connection), params)
                    .await
                    .map(Reply::Export)
            }
            Call::Import(params) => crate::agents::portable::rpc_import(
                self,
                connection.protocol_version(),
                Some(&connection.id),
                *params,
            )
            .await
            .map(Reply::Import),
            Call::ApprovalRespond(params) => {
                let branch = params
                    .branch_id
                    .clone()
                    .unwrap_or_else(|| DEFAULT_BRANCH_ID.into());
                let result = crate::permissions::approval::respond(
                    self.index.as_ref(),
                    &params.session_id,
                    &branch,
                    &params.request_id,
                    params.decision,
                    params.grant_scope,
                    params.reason,
                )
                .await
                .map(|_| Reply::empty());
                result.map_err(|error| {
                    let closing = usage.as_ref().is_some_and(|used| used.session.is_closing());
                    let live = !closing
                        && self
                            .index
                            .line(&params.session_id, &branch)
                            .ok()
                            .and_then(|line| line.context().state().ok())
                            .is_some_and(|state| !state.closed);
                    if error.is_closed() && live {
                        RpcError::reloading()
                    } else {
                        error
                    }
                })
            }
            Call::BranchCreate(params) => connection.create_branch(self, params).await,
            Call::BranchReplace(params) => connection.branch_replace(self, params).await,
            Call::BranchEnd(params) => connection.end_branch(self, params).await,
            Call::BranchSetDefault(params) => connection.set_default_branch(self, params).await,
            Call::SessionMethods(_) => crate::methods::session_listed(
                &self.management,
                &usage.expect("session.methods pins its Session").session,
            )
            .map(|mut methods| {
                if !connection.tool_live() {
                    methods.retain(|decl| decl.name != dim_agent_types::TOOL_LIVE_FEATURE);
                }
                if let Some(auth) = connection.submission_authorization.get() {
                    let writes = self.supports_submission(auth);
                    methods.retain(|decl| BoundAccess::method(&decl.name).allowed(writes));
                }
                Reply::SessionMethods(SessionMethodsResult { methods })
            }),
            Call::AgentCreate(params) => self
                .index
                .create(uuid::Uuid::new_v4(), params.profile, None)
                .await
                .map(|host| {
                    Reply::AgentCreated(AgentCreated {
                        agent_id: host.agent_id.clone(),
                    })
                })
                .map_err(RpcError::from),
            Call::AgentList => Ok(Reply::Agents(self.index.list())),
            Call::AgentGet(params) => {
                if let Some(reason) = self.index.unavailable_agent(&params.agent_id) {
                    return Some(Err(RpcError::from(AgentError::Storage(reason))));
                }
                match self.index.get(&params.agent_id).await {
                    Ok(Some(detail)) => Ok(Reply::AgentDetail(detail)),
                    Ok(None) => Err(agent_unknown()),
                    Err(error) => Err(RpcError::from(error)),
                }
            }
            Call::AgentUpdate(params) => {
                if let Some(reason) = self.index.unavailable_agent(&params.agent_id) {
                    return Some(Err(RpcError::from(AgentError::Storage(reason))));
                }
                self.index
                    .update_profile(&params.agent_id, params.profile)
                    .await
                    .map(Reply::AgentDetail)
                    .map_err(RpcError::from)
            }
            Call::AgentDelete(params) => {
                if let Some(reason) = self.index.unavailable_agent(&params.agent_id) {
                    return Some(Err(RpcError::from(AgentError::Storage(reason))));
                }
                match self.index.delete_agent(&params.agent_id).await {
                    Ok(()) => Ok(Reply::empty()),
                    Err(
                        error @ (crate::agents::AgentOpError::Unload(_)
                        | crate::agents::AgentOpError::Settle(_)),
                    ) => {
                        tracing::error!(%error, agent_id=%params.agent_id, "Agent delete failed");
                        Err(RpcError::from(error))
                    }
                    Err(error) => Err(RpcError::from(error)),
                }
            }
            Call::AgentClose(params) => {
                if let Some(reason) = self.index.unavailable_agent(&params.agent_id) {
                    return Some(Err(RpcError::from(AgentError::Storage(reason))));
                }
                if params.agent_id == self.index.default_agent_id() {
                    return Some(Err(RpcError::app(
                        -32000,
                        "agent_default",
                        "The default Agent cannot be closed",
                    )));
                }
                if self
                    .index
                    .host(Some(&params.agent_id))
                    .is_some_and(|host| host.is_external())
                {
                    return Some(Err(RpcError::app(
                        -32000,
                        "agent_driver_managed",
                        "External driver agents are managed by their plugin",
                    )));
                }
                if self
                    .index
                    .owner(&params.agent_id)
                    .is_some_and(|owner| owner.is_some())
                {
                    return Some(Err(crate::protocol::agent_unknown()));
                }
                match self.index.close(&params.agent_id).await {
                    Ok(()) => Ok(Reply::empty()),
                    Err(
                        error @ (crate::agents::AgentOpError::Unload(_)
                        | crate::agents::AgentOpError::Settle(_)),
                    ) => {
                        tracing::error!(%error, agent_id=%params.agent_id, "Agent close failed");
                        Err(RpcError::from(error))
                    }
                    Err(error) => Err(RpcError::from(error)),
                }
            }
            Call::AgentDriverProbe(params) => {
                let host = match self.index.host(Some(&params.agent_id)) {
                    Some(host) => host,
                    None => return Some(Err(agent_unknown())),
                };
                let registry = match self
                    .ctx
                    .get::<crate::agents::external_agents::ExternalTurnRegistry>()
                {
                    Some(registry) => registry,
                    None => return Some(Err(RpcError::reloading())),
                };
                crate::agents::external_agents::rpc::driver_probe(&registry, &host, &self.unloading)
                    .await
                    .map(Reply::AgentDriverProbe)
            }
            Call::AgentDriverConfigList(params) => {
                let host = match self.index.host(Some(&params.agent_id)) {
                    Some(host) => host,
                    None => return Some(Err(agent_unknown())),
                };
                let registry = match self
                    .ctx
                    .get::<crate::agents::external_agents::ExternalTurnRegistry>()
                {
                    Some(registry) => registry,
                    None => return Some(Err(RpcError::reloading())),
                };
                crate::agents::external_agents::rpc::driver_config_list(
                    &registry,
                    &host,
                    params,
                    &self.unloading,
                )
                .await
                .map(Reply::AgentDriverConfigList)
            }
            Call::AgentDriverConfigPatch(params) => {
                let host = match self.index.host(Some(&params.agent_id)) {
                    Some(host) => host,
                    None => return Some(Err(agent_unknown())),
                };
                let registry = match self
                    .ctx
                    .get::<crate::agents::external_agents::ExternalTurnRegistry>()
                {
                    Some(registry) => registry,
                    None => return Some(Err(RpcError::reloading())),
                };
                crate::agents::external_agents::rpc::driver_config_patch(
                    &registry,
                    &host,
                    params,
                    &self.unloading,
                )
                .await
                .map(Reply::AgentDriverConfigPatch)
            }
            _ => unreachable!("contributed methods are dispatched before session operations"),
        })
    }

    pub(super) async fn preview_model(
        &self,
        params: ModelPreview,
        scope: &str,
    ) -> Result<Reply, RpcError> {
        let cwd = session_cwd(&params.cwd).await?;
        if let Some(id) = params.session_id {
            use crate::agents::PreviewModel;
            let (agent, model, policy) = self
                .index
                .preview_configuration(&id, std::path::Path::new(&cwd))
                .await
                .map_err(crate::agents::AcquireSessionError::into_read_rpc_error)?;
            let external = crate::agents::external_agents::is_external_agent_id(&agent);
            let mut view = match model {
                PreviewModel::Adopted(settings) => {
                    let prefs = external
                        .then(|| external_model_preferences(settings.config.as_ref()))
                        .flatten();
                    let mut view = ModelConfigurationView::from(settings);
                    if view.model_preferences.is_none() {
                        view.model_preferences = prefs;
                    }
                    view
                }
                PreviewModel::Initial(initial) => {
                    let prefs = external
                        .then(|| external_model_preferences(initial.config.as_ref()))
                        .flatten();
                    if !external
                        && initial.capability_snapshot.is_none()
                        && let Some(provider) = self.ctx.get::<crate::provider::ProviderService>()
                    {
                        let mut view = ModelConfigurationView::from(initial.clone());
                        view.fill_from_catalog(
                            provider.adopt_capabilities(initial, &self.unloading).await,
                        );
                        view
                    } else {
                        let mut view = ModelConfigurationView::from(initial);
                        if view.model_preferences.is_none() {
                            view.model_preferences = prefs;
                        }
                        view
                    }
                }
            };
            if let Some(logical) = view.catalog_provider_id.take() {
                if let Some(snapshot) = &mut view.capability_snapshot {
                    snapshot.target.provider_id = logical.clone();
                }
                view.model.provider_id = logical;
            }
            return Ok(Reply::ModelPreview(ModelPreviewResult::selection(
                Some(agent),
                view,
                policy,
                None,
            )));
        }
        let host = self
            .index
            .host(params.agent_id.as_deref())
            .ok_or_else(agent_unknown)?;
        let host_profile = host.profile();
        let mut config =
            crate::agents::session_config(&host_profile, &self.config.session_defaults);
        config.cwd = cwd;
        if let Some(driver) = host.driver() {
            if params.startup.is_some() {
                return Err(RpcError::invalid(
                    "External driver sessions manage their own models",
                ));
            }
            config.model = dim_agent_types::ModelSelection {
                provider_id: params
                    .model
                    .as_ref()
                    .and_then(|model| model.provider.clone())
                    .unwrap_or_else(|| driver.driver_id.clone()),
                model_id: params
                    .model
                    .as_ref()
                    .and_then(|model| model.model_id.clone())
                    .unwrap_or_default(),
                capability_snapshot: None,
                config: None,
                metadata: None,
            };
            if let Some(preferences) = params.model_preferences {
                let update: ModelPreferenceUpdate = preferences.into();
                super::apply_external_reasoning_preference(&mut config.model, &update);
            }
            let prefs = external_model_preferences(config.model.config.as_ref());
            let mut view = ModelConfigurationView::from(config.model);
            view.model_preferences = prefs;
            return Ok(Reply::ModelPreview(ModelPreviewResult::selection(
                None,
                view,
                config.permission_policy,
                None,
            )));
        }
        let provider = host.native_provider(&self.ctx);
        let scope = provider
            .as_ref()
            .filter(|provider| params.startup.is_none() && provider.has_scoped_routes(scope))
            .map(|_| scope);
        let admission = self
            .session_model(
                &mut config,
                &host_profile,
                params.model,
                params.model_preferences.unwrap_or_default().into(),
                params.startup,
                scope,
            )
            .await?;
        if let (Some(provider), Some(scope)) = (provider, scope) {
            provider.scoped_model(scope, &config.model)?;
        }
        Ok(Reply::ModelPreview(ModelPreviewResult::selection(
            None,
            config.model.into(),
            config.permission_policy,
            admission
                .as_ref()
                .and_then(|admission| admission.auto_compact_window_elevation.clone()),
        )))
    }

    pub(crate) async fn session_model(
        &self,
        config: &mut dim_agent_runtime::SessionConfig,
        profile: &crate::agents::AgentProfile,
        model: Option<ModelSelection>,
        preferences: ModelPreferenceUpdate,
        startup: Option<crate::provider::StartupInput>,
        scope: Option<&str>,
    ) -> Result<Option<crate::provider::StartupSelection>, RpcError> {
        if !self.index.selects_models() && !preferences.is_empty() {
            return Err(RpcError::invalid(
                "Model preferences require the product provider",
            ));
        }
        if let Some(startup) = startup {
            if preferences.clears_reasoning() || preferences.clears_service_tier() {
                return Err(RpcError::invalid(
                    "Startup preferences accept set values only",
                ));
            }
            if self.config.product_home.is_none() {
                return Err(RpcError::invalid(
                    "Model startup requires the protected-local product entry",
                ));
            }
            let provider = self
                .ctx
                .get::<crate::provider::ProviderService>()
                .ok_or_else(RpcError::reloading)?;
            let target = model.unwrap_or_else(|| {
                profile
                    .model
                    .clone()
                    .map(|model| ModelSelection {
                        provider: Some(model.provider_id),
                        model_id: Some(model.model_id),
                    })
                    .unwrap_or_default()
            });
            let default_preview = scope.is_none()
                && target.provider.is_none()
                && target.model_id.is_none()
                && startup.connection.is_none();
            let admission = provider
                .startup_configuration(
                    target,
                    Path::new(&config.cwd),
                    preferences.values(),
                    startup,
                    scope,
                    None,
                    &self.unloading,
                )
                .await
                .map_err(|error| model_selection_error(error, default_preview))?;
            config.model = admission.model.clone();
            return Ok(Some(admission));
        }
        if self.index.selects_models() {
            let explicit = match model {
                Some(ModelSelection {
                    provider: Some(provider_id),
                    model_id: Some(model_id),
                }) => Some(dim_agent_types::ModelId {
                    provider_id,
                    model_id,
                }),
                None
                | Some(ModelSelection {
                    provider: None,
                    model_id: None,
                }) => None,
                _ => {
                    return Err(RpcError::invalid(
                        "Explicit model requires provider and modelId",
                    ));
                }
            };
            config.model = self
                .model_selection(
                    explicit.or_else(|| profile.model.clone()),
                    Some(PathBuf::from(&config.cwd)),
                    preferences,
                    scope,
                )
                .await?;
        } else if let Some(model) = model {
            config.model = dim_agent_types::ModelSelection {
                provider_id: model
                    .provider
                    .unwrap_or_else(|| config.model.provider_id.clone()),
                model_id: model
                    .model_id
                    .unwrap_or_else(|| config.model.model_id.clone()),
                capability_snapshot: None,
                config: None,
                metadata: None,
            };
        }
        Ok(None)
    }

    pub(super) async fn model_selection(
        &self,
        explicit: Option<dim_agent_types::ModelId>,
        cwd: Option<PathBuf>,
        preferences: ModelPreferenceUpdate,
        scope: Option<&str>,
    ) -> Result<dim_agent_types::ModelSelection, RpcError> {
        if self.config.product_home.is_some() {
            let provider = self
                .ctx
                .get::<crate::provider::ProviderService>()
                .ok_or_else(RpcError::reloading)?;
            let default_preview = scope.is_none() && explicit.is_none();
            return provider
                .configuration_with_preference_update(
                    explicit,
                    cwd.as_deref(),
                    preferences,
                    scope,
                    &self.unloading,
                )
                .await
                .map_err(|error| model_selection_error(error, default_preview));
        }
        if !preferences.is_empty() {
            return Err(provider_error(
                dim_agent_capabilities::host::HostError::failed(
                    "Model preferences require a catalog with capability declarations; configure the API-key model's generation settings in --model-config",
                ),
            ));
        }
        self.index
            .provider_service()
            .ok_or_else(RpcError::reloading)?
            .resolve(ResolveRequest {
                explicit,
                cwd: cwd.map(|path| path.to_string_lossy().into_owned()),
                reasoning_effort: None,
            })
            .await
            .map_err(port_error)
    }
}

pub(crate) struct RpcPlugin {
    config: Arc<ServerConfig>,
    root: Ctx,
    index: Key<AgentIndex>,
    collaboration: Key<crate::collaboration::Collaboration>,
    hub: Key<ConnectionHub>,
    control: Key<ProcessActivity>,
    loader: Key<rutis_loader::Loader>,
    management: Key<crate::methods::ManagementMethods>,
    callers: Key<Callers>,
}
impl RpcPlugin {
    pub fn new(names: &Names<'_>, config: Arc<ServerConfig>, root: Ctx) -> rutis::Result<Self> {
        Ok(Self {
            config,
            root,
            index: names.key()?,
            collaboration: names.key()?,
            hub: names.key()?,
            control: names.key()?,
            loader: names.key()?,
            management: names.key()?,
            callers: Key::of(),
        })
    }
}
impl DynPlugin for RpcPlugin {
    fn name(&self) -> &str {
        "Rpc"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.index.erase(),
            self.collaboration.erase(),
            self.hub.erase(),
            self.control.erase(),
            self.loader.erase(),
            self.management.erase(),
            self.callers.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let index = ctx.require_at(&self.index)?;
            let hub = ctx.require_at(&self.hub)?;
            let control = ctx.require_at(&self.control)?;
            let loader = ctx.require_at(&self.loader)?;
            let management = ctx.require_at(&self.management)?;
            let callers = ctx.require_at(&self.callers)?;
            let service = Arc::new(RpcService {
                index,
                ctx: self.root.clone(),
                management,
                loader: (*loader).clone(),
                stopping: ctx.cancellation_token(),
                control,
                config: self.config.clone(),
                callers,
                mcp: self.config.local_execution().then_some(()),
                commands: TaskTracker::new(),
                unloading: CancellationToken::new(),
            });
            let registered = service.clone();
            let handler = hub.clone();
            ctx.effect(move || async move {
                {
                    let mut handler = hub.rpc.write().expect("inbound handler");
                    if handler
                        .as_ref()
                        .is_some_and(|current| Arc::ptr_eq(current, &service))
                    {
                        *handler = None;
                    }
                }
                service.unloading.cancel();
                service.commands.close();
                service.commands.wait().await;
                service.callers.clear();
                Ok(())
            })?;
            handler.register(registered);
            Ok(Effect::Done)
        })
    }
}

pub(super) fn session_candidate(rpc: &RpcService, method: &str, params: &Value) -> bool {
    dim_agent_capabilities::methods::valid_name(method)
        && !rpc.management.holds(method)
        && params.get("sessionId").is_some()
}
