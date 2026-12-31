use super::*;

impl Worker {
    pub(super) async fn respond_question(
        &mut self,
        session_id: String,
        call: crate::model::question::Call,
        answers: Option<Vec<crate::model::question::Answer>>,
    ) {
        let params = crate::model::question::respond(&session_id, &call, answers.as_deref());
        match self
            .client
            .send(crate::model::question::RESPOND, params)
            .await
        {
            Ok(id) => self.question_responses.push((id, session_id, call)),
            Err(error) => self.send(Update::QuestionReply {
                session_id,
                call,
                reply: crate::model::question::Reply::Failed(error.to_string()),
            }),
        }
    }

    pub(super) async fn reply(
        &mut self,
        id: u64,
        result: Result<serde_json::Value, client::RpcError>,
    ) -> crate::Result<()> {
        if self
            .account_read
            .as_ref()
            .is_some_and(|(request, _)| *request == id)
        {
            let (_, read) = self.account_read.take().unwrap();
            self.account_reply(read, result).await;
            return Ok(());
        }
        if self.loop_request == Some(id) {
            self.loop_request = None;
            if !self.loop_stale {
                let active = result.as_ref().map_or(LoopCount::Unavailable, |reply| {
                    LoopCount::Known(
                        crate::model::loop_view::read_loops(reply)
                            .filter(crate::model::loop_view::Loop::is_live)
                            .count(),
                    )
                });
                if active != self.active_loops {
                    self.active_loops = active;
                    self.changed();
                }
            }
            return Ok(());
        }
        if let Some((request, picker)) = self.repository_request
            && request == id
        {
            self.repository_request = None;
            if let Ok(value) = result
                && let Ok(workspaces) = serde_json::from_value::<Vec<String>>(value)
                && !workspaces.is_empty()
            {
                self.send(Update::RepositoryWorkspaces { picker, workspaces });
            }
            return Ok(());
        }
        if self
            .account_expiration_request
            .as_ref()
            .is_some_and(|(request, _, _)| *request == id)
        {
            #[derive(Deserialize)]
            struct Reply {
                expiration: Option<Expiration>,
            }
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Expiration {
                #[serde(flatten)]
                generation: AccountGeneration,
                subscription_url: String,
            }
            let (_, deadline, confirmed) = self.account_expiration_request.take().unwrap();
            if let Ok(value) = result
                && let Ok(Reply {
                    expiration: Some(expiration),
                }) = serde_json::from_value(value)
                && Instant::now() < deadline
                && let Ok(Ok(current)) = tokio::time::timeout_at(
                    deadline.min(Instant::now() + Duration::from_millis(200)),
                    self.account_status(DIM_OAUTH_ID),
                )
                .await
                && Instant::now() < deadline
                && current.account.is_some()
                && current.generation == expiration.generation
                && confirmed.send(()).is_ok()
            {
                self.expired_account = Some(expiration.generation);
                self.send(Update::DimSubscriptionExpired(Some(
                    expiration.subscription_url,
                )));
            }
            return Ok(());
        }
        if let Some(index) = self
            .opening_reads
            .iter()
            .position(|(request, _)| *request == id)
        {
            let (_, kind) = self.opening_reads.remove(index);
            self.opening_reply(kind, result);
            return Ok(());
        }
        if self.owns_compaction(id) {
            self.compaction_reply(result);
            return Ok(());
        }
        if self
            .context_request
            .as_ref()
            .is_some_and(|(request, _)| *request == id)
        {
            let (_, report) = self
                .context_request
                .take()
                .expect("matched context request");
            let reading = result
                .map_err(|error| match app_error(&error) {
                    Some("context_not_configured") => {
                        "Context usage is known once a model has answered in this session"
                            .to_owned()
                    }
                    Some("context_usage_unavailable") => {
                        "Context usage will be available after the next model request".into()
                    }
                    Some("context_model_failed") => {
                        "Context usage needs the model's capabilities; select the model again"
                            .to_owned()
                    }
                    Some("unknown_method") => "This daemon does not track context usage".to_owned(),
                    _ => error.to_string(),
                })
                .and_then(|value| {
                    serde_json::from_value::<ContextUsage>(value)
                        .map_err(|error| format!("Invalid context usage reply: {error}"))
                });
            self.send(Update::Context(
                reading.as_ref().ok().map(ContextUsage::reading),
            ));
            if report {
                match reading {
                    Ok(usage) => {
                        let mut line = usage.describe();
                        let loaded = self
                            .task_history
                            .get(&self.default_branch)
                            .is_some_and(|history| history.done);
                        if let Some(cached) = self
                            .last_usage
                            .filter(|_| loaded)
                            .and_then(|usage| usage.percent())
                        {
                            line.push_str(" · last request cached ");
                            line.push_str(&cached);
                        }
                        if self.methods.contains("session.context.totals")
                            && let Ok(totals) = self
                                .client
                                .typed::<dim_agent_types::SessionUsageSummary>(
                                    "session.context.totals",
                                    json!({"sessionId": self.session_id}),
                                )
                                .await
                        {
                            line.push('\n');
                            line.push_str(&describe_session_totals(&totals));
                        }
                        self.report(line, false);
                    }
                    Err(error) => self.report(error, true),
                }
            }
            return Ok(());
        }
        if self
            .catalog_request
            .as_ref()
            .is_some_and(|(request, ..)| *request == id)
        {
            let (_, id, paged, scope, show_acp) = self
                .catalog_request
                .take()
                .expect("matched catalog request");
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Page {
                sessions: Vec<SessionSummary>,
                next_cursor: Option<String>,
            }
            let result = result.map_err(|error| error.to_string()).and_then(|value| {
                let (mut sessions, next_cursor) = if paged {
                    let page: Page = serde_json::from_value(value)
                        .map_err(|error| format!("Invalid catalog reply: {error}"))?;
                    (page.sessions, page.next_cursor)
                } else {
                    let sessions: Vec<SessionSummary> = serde_json::from_value(value)
                        .map_err(|error| format!("Invalid summaries reply: {error}"))?;
                    (sessions, None)
                };
                if !paged {
                    sessions.sort_by_key(|session| std::cmp::Reverse(session.updated_at));
                    let workspace = self.options.workspace().as_str();
                    sessions.retain(|session| match &scope {
                        SessionsScope::Local(None) => session.cwd == workspace,
                        SessionsScope::Local(Some(workspaces)) => workspaces.contains(&session.cwd),
                        SessionsScope::All => true,
                    });
                    sessions.retain(|session| {
                        if session.origin.as_deref() == Some("acp") {
                            show_acp
                        } else {
                            session.preview.is_some()
                        }
                    });
                }
                Ok((
                    sessions
                        .into_iter()
                        .map(|session| SessionItem {
                            id: session.session_id,
                            title: session.title,
                            preview: session.preview,
                            cwd: session.cwd,
                            updated_at: session.updated_at,
                            model: session.model.model_id,
                            origin: session.origin,
                            closed: session.closed,
                        })
                        .collect(),
                    next_cursor,
                ))
            });
            self.send(Update::Sessions { id, paged, result });
            return Ok(());
        }
        if let Some((request, _)) = &self.active_sessions_request
            && *request == id
        {
            let (_, request_id) = self
                .active_sessions_request
                .take()
                .expect("matched active sessions request");
            let result = match result {
                Ok(value) => {
                    match serde_json::from_value::<Vec<crate::commands::devices::Session>>(value) {
                        Ok(sessions) => Ok(sessions
                            .into_iter()
                            .map(|session| crate::model::session::ActiveSessionItem {
                                id: session.session_id,
                                title: session.title,
                                cwd: session.cwd,
                                running: session.running,
                                updated_at: session.updated_at,
                            })
                            .collect()),
                        Err(error) => Err(crate::model::session::ActiveSessionsError::Failed(
                            format!("Invalid active sessions reply: {error}"),
                        )),
                    }
                }
                Err(error) if error.code == -32601 => {
                    Err(crate::model::session::ActiveSessionsError::Unsupported)
                }
                Err(error) => Err(crate::model::session::ActiveSessionsError::Failed(
                    error.to_string(),
                )),
            };
            self.send(Update::ActiveSessions {
                id: request_id,
                result,
            });
            return Ok(());
        }
        if let Some(index) = self
            .question_responses
            .iter()
            .position(|(request, _, _)| *request == id)
        {
            let (_, session_id, call) = self.question_responses.remove(index);
            let reply = crate::model::question::reply(&result);
            if session_id == self.session_id && reply == crate::model::question::Reply::Accepted {
                self.projection.questions.remove(&call);
                self.changed();
            }
            self.send(Update::QuestionReply {
                session_id,
                call,
                reply,
            });
            return Ok(());
        }
        if self.members.owns(id) {
            self.member_reply(id, result).await;
            return Ok(());
        }
        if self
            .task_history_request
            .as_ref()
            .is_some_and(|request| request.id == id)
        {
            return self.task_history_reply(result).await;
        }
        if self.task_stops.as_ref().is_some_and(|batch| {
            batch
                .request
                .as_ref()
                .is_some_and(|(request, _, _)| *request == id)
        }) {
            self.task_stop_reply(result);
            return Ok(());
        }
        if self
            .workflow
            .request
            .as_ref()
            .is_some_and(|request| request.id == id)
        {
            self.workflow_reply(result);
            return Ok(());
        }
        if let Some(index) = self
            .workflow
            .controls
            .iter()
            .position(|control| control.id == id)
        {
            self.workflow_control_reply(index, result);
            return Ok(());
        }
        if self
            .output_request
            .is_some_and(|(request, _)| request == id)
        {
            let (_, current) = self.output_request.take().expect("matched output request");
            if current && let Some(output) = &mut self.output {
                #[derive(Deserialize)]
                struct Reply {
                    text: String,
                }
                let (text, state) = match result {
                    Ok(value) => match serde_json::from_value::<Reply>(value) {
                        Ok(reply) => (Some(reply.text), TaskOutputState::Live),
                        Err(_) => (
                            None,
                            TaskOutputState::ReadError(
                                "Invalid session.exec.output response".into(),
                            ),
                        ),
                    },
                    Err(error) => (
                        None,
                        match app_error(&error) {
                            Some("exec_task_unknown") => TaskOutputState::Unavailable,
                            Some("unknown_method") => TaskOutputState::Unsupported,
                            _ => TaskOutputState::ReadError(error.to_string()),
                        },
                    ),
                };
                output.poll_at = matches!(&state, TaskOutputState::Live)
                    .then(|| tokio::time::Instant::now() + OUTPUT_INTERVAL);
                let target = output.target.clone();
                self.send(Update::TaskOutput {
                    projection_id: self.projection_id,
                    target,
                    text,
                    state,
                });
            }
            return Ok(());
        }
        if let Some(index) = self
            .compact_requests
            .iter()
            .position(|request| *request == id)
        {
            self.compact_requests.remove(index);
            if let Some(reply) = compact_reply(result) {
                self.send(Update::Compacted(reply));
            }
            return Ok(());
        }
        if let Some(index) = self.shell_stops.iter().position(|stop| *stop == id) {
            self.shell_stops.remove(index);
            if let Err(error) = result {
                self.send(Update::Notice(format!("Shell stop: {error}")));
            } else if let Some(ShellState::Detached { poll_at, .. }) = &mut self.shell {
                *poll_at = Instant::now();
            }
            return Ok(());
        }
        if self.shell_list_request == Some(id) {
            self.shell_list_request = None;
            if let Some(ShellState::Detached { .. }) = &self.shell {
                match result {
                    Ok(value) => match serde_json::from_value::<ShellList>(value) {
                        Ok(list)
                            if self.shell.as_ref().is_some_and(|shell| {
                                list.runs.iter().any(|run| run.run_id == shell.run_id())
                            }) =>
                        {
                            if let Some(ShellState::Detached { poll_at, .. }) = &mut self.shell {
                                *poll_at = Instant::now() + SHELL_LIST_INTERVAL;
                            }
                        }
                        Ok(_) => {
                            if let Some(ShellState::Detached {
                                branch_id,
                                private: false,
                                after_seq,
                                ..
                            }) = &self.shell
                            {
                                let branch_id = branch_id.clone();
                                let after =
                                    self.cursors.get(&branch_id).copied().unwrap_or(*after_seq);
                                match self
                                    .catch_up_branch(&self.session_id.clone(), &branch_id, after)
                                    .await
                                {
                                    Ok(_) => {}
                                    Err(error) if client::is_reconnectable_error(&error) => {
                                        return Err(error);
                                    }
                                    Err(_) => {}
                                }
                            }
                            if let Some(shell) = self.shell.take() {
                                self.send(Update::ShellDone {
                                    run_id: shell.run_id().to_owned(),
                                    result: Err("App Server connection closed".into()),
                                });
                            }
                        }
                        Err(_) => {
                            if let Some(shell) = self.shell.take() {
                                self.send(Update::ShellDone {
                                    run_id: shell.run_id().to_owned(),
                                    result: Err("App Server connection closed".into()),
                                });
                            }
                        }
                    },
                    Err(error) => {
                        if client::is_shutdown_rpc_error(&error) {
                            return Err(error.into());
                        }
                        if let Some(shell) = self.shell.take() {
                            self.send(Update::ShellDone {
                                run_id: shell.run_id().to_owned(),
                                result: Err("App Server connection closed".into()),
                            });
                        }
                    }
                }
            }
            return Ok(());
        }
        if matches!(&self.shell, Some(ShellState::Request { id: request, .. }) if *request == id) {
            let run_id = self.shell.take().expect("shell run").run_id().to_owned();
            let result = result
                .map_err(|error| match app_error(&error) {
                    Some("operation_interrupted") => {
                        format!("{error}; the command may still be running")
                    }
                    _ => error.to_string(),
                })
                .and_then(|value| {
                    serde_json::from_value(value).map_err(|_| "Invalid shell.run reply".to_owned())
                });
            self.send(Update::ShellDone { run_id, result });
        }
        Ok(())
    }

    pub(super) fn apply(&mut self, branch_id: &str, event: Event) {
        self.fold(branch_id, event, false);
    }

    pub(super) fn replay(&mut self, branch_id: &str, event: Event) {
        self.fold(branch_id, event, true);
    }

    pub(super) fn fold(&mut self, branch_id: &str, event: Event, replayed: bool) {
        if let EventContent::InputConsumed(data) = &event.content
            && branch_id != ROOT_BRANCH_ID
            && let Some(history) = self.task_history.get_mut(branch_id)
        {
            history.consumed.insert(data.input_id.clone());
        }
        if let EventContent::Configuration(configuration) = &event.content {
            if self
                .line_configurations
                .get(branch_id)
                .is_none_or(|known| known.sequence < event.sequence)
            {
                self.line_configurations.insert(
                    branch_id.to_owned(),
                    LineConfiguration {
                        sequence: event.sequence,
                        configuration: configuration.clone(),
                    },
                );
            }
            if branch_id == self.default_branch && event.sequence > self.model_through {
                self.model_through = event.sequence;
                self.model = Some(configuration.clone());
                self.send(Update::Ready(configuration.clone()));
            }
        }
        self.discover_task_branches(&event);
        let captured = if self.report_available()
            && (branch_id == self.focus || self.side.as_deref() == Some(branch_id))
        {
            crate::projection::report::Captured::event(&event)
        } else {
            None
        };
        let inline_report = captured.as_ref().is_some_and(|error| {
            matches!(
                error.operation,
                crate::projection::report::Operation::ModelGeneration
            )
        });
        let mut inline_shown = false;
        if let Some(line) = self.lines.get_mut(branch_id)
            && event.sequence > line.cursor
        {
            line.cursor = event.sequence;
            let previous_rows = line.projection.rows().len();
            match replayed {
                true => line.projection.replay(branch_id, &event),
                false => line.projection.apply(branch_id, &event),
            }
            inline_shown = inline_report && line.projection.mark_reportable_error(previous_rows);
        }
        let cursor = self.cursors.entry(branch_id.to_owned()).or_default();
        if event.sequence <= *cursor {
            if replayed {
                self.projection.line_event(branch_id, &event);
            }
            return;
        }
        *cursor = event.sequence;
        self.discover_workflow(branch_id, &event);
        if branch_id == self.default_branch
            && let EventContent::PermissionChanged(data) = &event.content
        {
            self.opening_reads
                .retain(|(_, kind)| !matches!(kind, OpeningRead::Permissions { .. }));
            self.permissions_pending = false;
            self.send(Update::Permissions(Ok(data.policy.clone())));
        }
        if branch_id == self.default_branch
            && matches!(
                event.content,
                EventContent::Compaction(_) | EventContent::CompactionSummary(_)
            )
        {
            self.context_stale = true;
        }
        if branch_id == self.default_branch
            && let EventContent::ModelUsage(data) = &event.content
        {
            self.last_usage = Some(LastUsage {
                prompt_tokens: tokens(data.usage.prompt_tokens),
                cache_read_tokens: data.usage.cache_read_tokens.map(tokens),
            });
        }
        let previous_rows = self.projection.rows().len();
        match replayed {
            true => self.projection.replay(branch_id, &event),
            false => self.projection.apply(branch_id, &event),
        }
        if let Some(error) = captured
            && (!inline_report
                || self.projection.mark_reportable_error(previous_rows)
                || inline_shown)
        {
            self.reportable(error, false);
        }
        if let EventContent::Input(data) = &event.content
            && data.user.is_none()
            && let Some(parsed) = data.blocks.iter().find_map(|block| {
                let dim_agent_types::InputBlock::Raw { text, .. } = block;
                crate::model::shell::ShellRun::parse(text)
            })
        {
            match &mut self.shell {
                Some(ShellState::Request {
                    branch_id: sb,
                    command,
                    private: false,
                    after_seq,
                    recorded_seq,
                    ..
                }) if sb == branch_id
                    && command == &parsed.command
                    && event.sequence > *after_seq =>
                {
                    *recorded_seq = Some(event.sequence);
                }
                Some(ShellState::Detached {
                    branch_id: sb,
                    command,
                    private: false,
                    after_seq,
                    ..
                }) if sb == branch_id
                    && command == &parsed.command
                    && event.sequence > *after_seq =>
                {
                    let run_id = self.shell.take().expect("shell").run_id().to_owned();
                    self.shell_list_request = None;
                    self.send(Update::ShellDone {
                        run_id,
                        result: Ok(recorded_shell_result(event.sequence)),
                    });
                    self.publish();
                    return;
                }
                _ => {}
            }
        }
        if let EventContent::ExecEnded(data) = &event.content
            && self.output.as_ref().is_some_and(|output| {
                output.target.branch_id == branch_id && output.target.task_id == data.task_id
            })
        {
            self.watch_task_output(None);
            self.publish();
            return;
        }
        self.changed();
    }

    pub(super) fn line_views(&self) -> Vec<LineView> {
        let running = |id: &str| self.task_history.get(id).and_then(|branch| branch.running);
        let mut lines = vec![LineView {
            id: ROOT_BRANCH_ID.into(),
            parent: None,
            title: None,
            purpose: String::new(),
            state: LineState::Main,
            running: running(ROOT_BRANCH_ID),
            branch_point: None,
            cut: None,
        }];
        lines.extend(
            self.projection
                .line_views()
                .iter()
                .cloned()
                .map(|mut line| {
                    line.running = running(&line.id);
                    if line.state == LineState::Waiting && line.running == Some(true) {
                        line.state = LineState::Working;
                    }
                    line
                }),
        );
        lines
    }

    pub(super) async fn set_default_line(
        &mut self,
        session_id: String,
        projection_id: u64,
        branch_id: String,
    ) {
        if !self.attached(&session_id, projection_id) {
            self.send(Update::Notice(
                "Session attachment changed; reopen the lines before choosing one".into(),
            ));
            return;
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Reply {
            default_branch_id: String,
        }
        match self
            .client
            .typed::<Reply>(
                "session.branch_set_default",
                json!({"sessionId": self.session_id, "branchId": branch_id.clone()}),
            )
            .await
        {
            Ok(reply) => {
                self.default_branch = reply.default_branch_id;
                self.moves += 1;
                self.continue_on_line().await;
            }
            Err(error) => self.send(Update::LineRefusal {
                projection_id,
                branch_id,
                text: error.to_string(),
            }),
        }
    }

    pub(super) async fn continue_on_line(&mut self) {
        self.side = None;
        self.reset_inherited();
        self.directory_request = None;
        self.last_usage = None;
        self.context_request = None;
        self.model_through = 0;
        self.model = None;
        self.unreadable_line = None;
        self.adopt_default_model().await;
        self.send(Update::PermissionsUnknown);
        self.permissions_pending = self.client.supports(&permission::PRESET_METHODS);
        self.focus_line(self.default_branch.clone()).await;
        self.request_default_permissions(true).await;
        let line = self.default_branch.clone();
        self.request_context(false, &line).await;
    }

    pub(super) async fn line_configuration(
        &mut self,
        line: &str,
        through: Option<u64>,
    ) -> Option<(u64, Option<Configuration>)> {
        let reported = self.unreadable_line.as_deref() == Some(line);
        if !self.client.offers("session.model.get") {
            if !reported {
                self.unreadable_line = Some(line.to_owned());
                self.send(Update::Notice(format!(
                    "Configuration: this server cannot read line {line}"
                )));
            }
            return None;
        }
        match dim_client::configuration::adopted(&mut self.client, &self.session_id, line, through)
            .await
        {
            Ok(adopted) => Some(adopted),
            Err(error) => {
                if !reported {
                    self.unreadable_line = Some(line.to_owned());
                    self.send(Update::Notice(format!("Configuration: {error}")));
                }
                None
            }
        }
    }

    pub(super) async fn focus_line(&mut self, line: String) {
        if line != ROOT_BRANCH_ID && !self.task_history.contains_key(&line) {
            self.send(Update::Notice(format!("No line {line} in this session")));
            return;
        }
        if line != ROOT_BRANCH_ID && self.projection.creation_failed(&line) {
            self.send(Update::Notice(format!("Line creation failed: {line}")));
            return;
        }
        self.following_default = line == self.default_branch;
        self.focus_reset_revision += 1;
        if line == ROOT_BRANCH_ID {
            self.root_projection();
        } else {
            self.line_projection(&line);
        }
        if self.focus != line {
            self.focus = line;
            self.reset_loops();
        }
        self.side = None;
        self.begin_inherited();
        self.publish();
        if self.focus != ROOT_BRANCH_ID && self.client.supports(&["session.branch.get"]) {
            match self
                .client
                .typed::<dim_client::wire::BranchEntry>(
                    "session.branch.get",
                    json!({"sessionId":self.session_id,"branchId":self.focus}),
                )
                .await
            {
                Ok(entry) => {
                    self.projection.directory(&entry);
                    self.publish();
                }
                Err(error) => self.send(Update::Notice(format!("Branch details: {error}"))),
            }
        }
    }

    pub(super) async fn last_assistant_message(&mut self) -> crate::Result<Option<String>> {
        let branch = self.focus.clone();
        if let Some(text) = self.assistant_message_in(&branch, None, None).await? {
            return Ok(Some(text));
        }
        if self.focus != self.default_branch || self.default_branch == ROOT_BRANCH_ID {
            return Ok(None);
        }
        let (segments, reaches_root) = self.ancestor_chain().unwrap_or_default();
        let deadline = Instant::now() + INHERITED_TIMEOUT;
        for spec in segments {
            if let Some(text) = self
                .assistant_message_in(&spec.branch_id, Some(spec.cut), Some(deadline))
                .await?
            {
                return Ok(Some(text));
            }
        }
        if !reaches_root {
            return Err("Could not copy: earlier branch history is incomplete.".into());
        }
        Ok(None)
    }

    pub(super) async fn assistant_message_in(
        &mut self,
        branch: &str,
        through: Option<u64>,
        deadline: Option<Instant>,
    ) -> crate::Result<Option<String>> {
        let mut window = match through {
            Some(cut) => dim_client::window::Window::through(cut),
            None => dim_client::window::Window::default(),
        };
        let (display, mode) = self.history_read();
        let mode = match mode {
            dim_client::window::DisplayMode::Tail => dim_client::window::DisplayMode::Legacy,
            mode => mode,
        };
        let indexed = mode.is_transcript();
        let mut turn = Vec::new();
        loop {
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return Err("Could not copy: earlier history read timed out.".into());
            }
            let params = window.params_with_display(&self.session_id, branch, mode);
            let method = if display {
                "session.history.display"
            } else {
                "session.history"
            };
            let id = self.client.send(method, params).await?;
            let value = match deadline {
                Some(deadline) => {
                    match tokio::time::timeout_at(deadline, self.client.response(id)).await {
                        Ok(result) => result?,
                        Err(_) => {
                            return Err("Could not copy: earlier history read timed out.".into());
                        }
                    }
                }
                None => self.client.response(id).await?,
            };
            let (page, at_start): (dim_client::wire::HistoryWindow, bool) = if display {
                let page: dim_client::wire::DisplayPage = serde_json::from_value(value)?;
                let at_start = indexed && page.done();
                (page.into(), at_start)
            } else {
                (serde_json::from_value(value)?, false)
            };
            let before = page.next(window.before, window.through)?;
            for value in page.events.into_iter().rev() {
                let event: Event = serde_json::from_value(value)?;
                match &event.content {
                    EventContent::Text(_)
                    | EventContent::ToolUse(_)
                    | EventContent::ModelEnd(_) => turn.push(event),
                    EventContent::TurnEnd(_)
                        if let Some(text) = Self::assistant_in_turn(branch, &mut turn) =>
                    {
                        return Ok(Some(text));
                    }
                    _ => {}
                }
            }
            let Some(before) = before.filter(|_| !at_start) else {
                return Ok(Self::assistant_in_turn(branch, &mut turn));
            };
            window = dim_client::window::Window::earlier(before, page.through);
        }
    }

    pub(super) fn assistant_in_turn(branch: &str, reversed: &mut Vec<Event>) -> Option<String> {
        let mut projection = Projection::for_branch(branch);
        for event in reversed.drain(..).rev() {
            projection.replay(branch, &event);
        }
        projection
            .rows()
            .iter()
            .rev()
            .find(|row| {
                row.kind == crate::model::view::RowKind::AssistantMessage
                    && !row.text.trim().is_empty()
            })
            .map(|row| row.text.clone())
    }

    pub(super) fn shown(&self) -> &Projection {
        self.projection_on(&self.focus)
    }

    pub(super) fn projection_on(&self, branch: &str) -> &Projection {
        self.lines
            .get(branch)
            .filter(|_| branch != ROOT_BRANCH_ID)
            .map_or(&self.projection, |line| &line.projection)
    }

    pub(super) fn changed(&mut self) {
        self.publish_at
            .get_or_insert_with(|| tokio::time::Instant::now() + PUBLISH_INTERVAL);
    }

    pub(super) fn publish(&mut self) {
        self.publish_at = None;
        self.retired_inputs.retain(|id, _| {
            self.projection.held_input(id).is_some()
                || self
                    .lines
                    .values()
                    .any(|line| line.projection.held_input(id).is_some())
        });
        let mut snapshot = self.shown().snapshot();
        snapshot.active_loops = self.active_loops;
        snapshot.lines = self.line_views();
        snapshot.unread_lines = snapshot
            .lines
            .iter()
            .filter(|line| {
                self.task_history
                    .get(&line.id)
                    .is_some_and(|history| history.latest_reply > history.seen_reply)
            })
            .map(|line| line.id.clone())
            .collect();
        snapshot.side = self.side.as_ref().and_then(|id| {
            let line = snapshot.lines.iter().find(|line| &line.id == id)?;
            Some(SideLine {
                id: id.clone(),
                title: line.title.clone(),
                purpose: line.purpose.clone(),
                state: line.state.clone(),
                rows: self
                    .lines
                    .get(id)
                    .map_or_else(Vec::new, |line| line.projection.rows().to_vec()),
            })
        });
        snapshot.default_branch_id = self.default_branch.clone();
        snapshot.focus = self.focus.clone();
        snapshot.focus_reset_revision = self.focus_reset_revision;
        snapshot.main_topic = self.projection.first_message();
        if self.focus == self.default_branch
            && let Some(inherited) = &self.inherited
        {
            let mut rows: Vec<_> = inherited.rows().cloned().collect();
            if !rows.is_empty() {
                rows.append(&mut snapshot.rows);
                snapshot.rows = rows;
                snapshot.main_topic = inherited
                    .rows()
                    .find(|row| row.kind == crate::model::view::RowKind::UserMessage)
                    .map(|row| row.text.clone())
                    .or(snapshot.main_topic);
            }
        }
        snapshot.session_title = self.session_title.clone();
        if self.focus != ROOT_BRANCH_ID {
            snapshot.approvals = self.projection.approvals();
            snapshot.questions = self.projection.questions();
            snapshot.tasks = self.projection.tasks().to_vec();
        }
        snapshot.session_id = self.session_id.clone();
        snapshot.projection_id = self.projection_id;
        snapshot.stream_revision = self.stream_revision;
        let shown = self.task_history.get(&self.focus);
        let window_complete = shown.is_some_and(|branch| branch.window_complete);
        let holding = self.focus == self.default_branch
            && self
                .inherited
                .as_mut()
                .is_some_and(InheritedHistory::hold_history);
        snapshot.history_complete = window_complete && !holding;
        if window_complete
            && !holding
            && self.focus == self.default_branch
            && let Some(inherited) = &mut self.inherited
        {
            inherited.settle_first_frame();
        }
        snapshot.window_error = shown.and_then(|branch| branch.window_error.clone());
        snapshot.earlier = self.earlier_view();
        snapshot.task_history_loading = self
            .task_history
            .values()
            .filter(|branch| !branch.done && branch.error.is_none())
            .count();
        snapshot.task_history_errors = self
            .task_history
            .iter()
            .filter_map(|(id, branch)| branch.error.as_ref().map(|error| format!("{id}: {error}")))
            .collect();
        snapshot.task_history_errors.sort();
        snapshot.workflow = self
            .workflow
            .inventory(self.client.supports(&["workflow.status"]));
        snapshot.workflow_control = self.client.supports(&["workflow.control"]);
        snapshot.branch_create_title = self
            .client
            .offers(crate::model::session::BRANCH_CREATE_TITLE_FEATURE);
        self.send(Update::Snapshot(Box::new(snapshot)));
        self.publish_member();
    }

    pub(super) fn send(&self, update: Update) {
        let _ = self.updates.send(update);
    }
    pub(super) fn fail(&self, error: crate::Error) {
        if self.startup_pending {
            self.send(Update::StartupFailed {
                message: client::startup_failure_text(&error),
                resumable: client::resume_can_succeed(&error),
            });
        } else {
            self.send(Update::Failed(error.to_string()));
        }
    }
}

pub(super) fn group(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

pub(super) fn model_outcome(
    metadata: Option<&crate::wire::CatalogPreferences>,
    listed_by: &str,
) -> ModelOutcome {
    let Some(metadata) = metadata else {
        return ModelOutcome::Unidentified;
    };
    let Some(identification) = metadata.identification.as_ref() else {
        return ModelOutcome::Unidentified;
    };
    if identification.rule == "ambiguous" {
        return ModelOutcome::Ambiguous {
            candidates: identification
                .candidates
                .iter()
                .map(|candidate| format!("{}/{}", candidate.provider_id, candidate.model_id))
                .collect(),
        };
    }
    ModelOutcome::Identified {
        provider_id: metadata
            .matched_provider_id
            .as_deref()
            .unwrap_or(listed_by)
            .to_owned(),
        model_id: metadata.matched_model_id.clone().unwrap_or_default(),
        inferred: identification.rule == "merge",
    }
}

pub(super) fn effort_choices(
    capabilities: &dim_agent_types::CatalogCapabilities,
    reasoning: Option<&dim_agent_types::ModelReasoning>,
) -> (Vec<String>, Option<String>) {
    let Some(reasoning) = reasoning else {
        return (Vec::new(), None);
    };
    if !reasoning.supported || !capabilities.reasoning {
        return (Vec::new(), None);
    }
    let efforts = reasoning.offered_efforts();
    let default = reasoning
        .effort
        .clone()
        .filter(|effort| efforts.iter().any(|option| option == effort));
    (efforts, default)
}

pub(crate) async fn adopt_startup(
    client: &mut Client,
    options: &Options,
    session_id: &str,
    branch: &str,
) -> crate::Result<Option<crate::wire::AutoCompactWindowElevation>> {
    if options.startup.is_none() && options.effort.is_none() && options.model.is_none() {
        return Ok(None);
    }
    let mut params = json!({"sessionId":session_id,"branchId":branch});
    if let Some(startup) = &options.startup {
        params["startup"] = startup.clone();
    }
    if let Some(model) = &options.model {
        params["modelId"] = json!(model);
    }
    if let Some(provider) = &options.provider {
        params["providerId"] = json!(provider);
    }
    if let Some(preferences) = options.creation_preferences() {
        params["modelPreferences"] = preferences;
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Updated {
        #[serde(default)]
        auto_compact_window_elevation: Option<crate::wire::AutoCompactWindowElevation>,
    }
    let updated: Updated = client
        .typed("session.model.update", params)
        .await
        .map_err(|error| {
            client::resume_failure(
                "Cannot adopt startup configuration for resumed Session",
                error,
            )
        })?;
    Ok(updated.auto_compact_window_elevation)
}

pub(super) fn selection_version(reply: serde_json::Value) -> crate::Result<Option<u32>> {
    #[derive(Deserialize)]
    struct Selection {
        version: u32,
    }
    #[derive(Deserialize)]
    struct Current {
        selection: Option<Selection>,
    }
    let current: Current =
        serde_json::from_value(reply).map_err(|_| "Invalid provider.selection response")?;
    Ok(current.selection.map(|selection| selection.version))
}

pub(crate) async fn clear_model_preferences(
    client: &mut Client,
    provider_id: &str,
    model_id: &str,
    expected_version: u32,
) -> crate::Result<()> {
    client.rpc("provider.preferences.update", json!({
        "providerId": provider_id, "modelId": model_id, "expectedVersion": expected_version,
        "patch": {"reasoningEffort": {"action": "clear"}, "serviceTier": {"action": "clear"}}
    })).await?;
    Ok(())
}

pub(crate) async fn clear_saved_model_preferences(
    client: &mut Client,
    provider_id: &str,
    model_id: &str,
) -> crate::Result<()> {
    let snapshot: ProviderManagement = client
        .typed(
            "provider.management",
            json!({"providerId": provider_id, "modelId": model_id}),
        )
        .await?;
    let version = snapshot
        .providers
        .into_iter()
        .next()
        .ok_or("Provider management entry is missing")?
        .info
        .version
        .ok_or("Provider catalog must be refreshed before editing preferences")?;
    clear_model_preferences(client, provider_id, model_id, version).await
}

pub(crate) enum LimitTarget {
    Model(String),
    Missing,
}

pub(crate) async fn declare_model_limits(
    client: &mut Client,
    provider_id: &str,
    target: LimitTarget,
    context_window: u64,
    max_output_tokens: u64,
) -> crate::Result<()> {
    let mut params = json!({"providerId": provider_id});
    if let LimitTarget::Model(model_id) = &target {
        params["modelId"] = json!(model_id);
    }
    let snapshot: ProviderCatalogSnapshot = client.typed("provider.catalog", params).await?;
    let catalog = snapshot
        .catalog
        .ok_or("Provider catalog must be refreshed before declaring model limits")?;
    let mut version = catalog.version;
    let targets: Vec<(String, Vec<String>)> = match target {
        LimitTarget::Model(model) => vec![(
            model,
            vec!["contextWindow".into(), "maxOutputTokens".into()],
        )],
        LimitTarget::Missing => {
            let disabled = catalog.disabled_model_ids;
            catalog
                .models
                .into_iter()
                .filter(|model| {
                    crate::limits_undeclared(
                        &model.missing_limits,
                        model.unavailable_reason.as_deref(),
                        disabled.contains(&model.id),
                    )
                })
                .map(|model| (model.id, model.missing_limits))
                .collect()
        }
    };
    for (model_id, missing) in targets {
        #[derive(Deserialize)]
        struct Edited {
            version: u32,
        }
        let mut edit = serde_json::Map::new();
        for field in missing {
            match field.as_str() {
                "contextWindow" => {
                    edit.insert("contextWindow".into(), json!(context_window));
                }
                "maxOutputTokens" => {
                    edit.insert("maxOutputTokens".into(), json!(max_output_tokens));
                }
                _ => {}
            }
        }
        let edited: Edited = client
            .typed(
                "provider.models.edit",
                json!({
                    "providerId": provider_id,
                    "expectedVersion": version,
                    "modelId": model_id,
                    "edit": edit,
                    "reply": "summary",
                }),
            )
            .await
            .map_err(|error| match client::app_error(&error) {
                Some("provider_conflict") if !error.to_string().contains("reread") => {
                    format!("{error}; reread before retrying").into()
                }
                _ => error,
            })?;
        version = edited.version;
    }
    Ok(())
}

pub(super) fn no_session(error: &crate::Error) -> String {
    match error.downcast_ref::<client::RpcError>().and_then(app_error) {
        Some("provider_failed") => NO_SESSION.to_owned(),
        _ => format!("{error}. {NO_SESSION}"),
    }
}

pub(super) fn app_error(error: &client::RpcError) -> Option<&str> {
    error
        .data
        .as_ref()
        .and_then(|data| data.get("appError"))
        .and_then(serde_json::Value::as_str)
}

pub(super) fn compact_reply(
    result: Result<serde_json::Value, client::RpcError>,
) -> Option<CompactReply> {
    #[derive(Deserialize)]
    #[serde(tag = "status", rename_all = "snake_case")]
    enum Reply {
        Completed {},
        Skipped { reason: String },
    }
    match result {
        Ok(value) => match serde_json::from_value::<Reply>(value) {
            Ok(Reply::Skipped { reason }) if reason == dim_agent_types::COMPACTION_BUSY => {
                Some(CompactReply::Busy)
            }
            Ok(Reply::Completed { .. } | Reply::Skipped { .. }) => None,
            Err(_) => Some(CompactReply::Failed(
                "Invalid session.context.compact response".into(),
            )),
        },
        Err(error) => match app_error(&error) {
            Some("unknown_method") => Some(CompactReply::Unsupported),
            Some("compaction_failed" | "compaction_cancelled") => None,
            _ => Some(CompactReply::Failed(error.message)),
        },
    }
}

pub(super) fn scope_cwd(workspace: &str, scope: &SessionsScope) -> Option<serde_json::Value> {
    match scope {
        SessionsScope::Local(None) => Some(json!(workspace)),
        SessionsScope::Local(Some(workspaces)) => Some(json!(workspaces)),
        SessionsScope::All => None,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SessionSummary {
    pub(super) session_id: String,
    pub(super) cwd: String,
    pub(super) model: ModelId,
    pub(super) updated_at: u64,
    #[serde(default)]
    pub(super) preview: Option<String>,
    pub(super) title: Option<String>,
    #[serde(default)]
    pub(super) origin: Option<String>,
    #[serde(default)]
    pub(super) closed: bool,
}

pub(super) fn execution_preserved(value: &serde_json::Value) -> PreservedExecution {
    let document = value.get("document");
    let strict = document
        .and_then(|document| document.get("strict"))
        .and_then(|strict| strict.as_bool())
        .unwrap_or(false);
    let env = document
        .and_then(|document| document.get("env"))
        .and_then(|env| env.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    PreservedExecution { strict, env }
}

pub(super) fn isolation_update_document(
    sandbox: bool,
    network: bool,
    preserved: Option<&PreservedExecution>,
) -> serde_json::Value {
    let mut document = json!({"sandbox": sandbox, "network": network});
    if let Some(preserved) = preserved {
        if preserved.strict {
            document["strict"] = json!(true);
        }
        if !preserved.env.is_empty() {
            document["env"] = json!(preserved.env);
        }
    }
    document
}

pub(super) fn execution_snapshot(value: serde_json::Value) -> Result<ExecutionSnapshot, String> {
    let revision = value
        .get("revision")
        .and_then(|value| value.as_str())
        .ok_or_else(|| "execution settings response has no revision".to_string())?
        .to_owned();
    let document = value.get("document").cloned().unwrap_or_else(|| json!({}));
    Ok(ExecutionSnapshot {
        revision,
        sandbox: document
            .get("sandbox")
            .and_then(|value| value.as_bool())
            .unwrap_or(true),
        network: document
            .get("network")
            .and_then(|value| value.as_bool())
            .unwrap_or(true),
    })
}

pub(super) fn suggestion_setting(value: serde_json::Value) -> Result<SuggestionSetting, String> {
    let revision = value
        .get("revision")
        .and_then(|value| value.as_str())
        .ok_or_else(|| "prompt suggestion settings response has no revision".to_string())?
        .to_owned();
    let document = value
        .get("document")
        .cloned()
        .ok_or_else(|| "prompt suggestion settings response has no document".to_string())?;
    let document = serde_json::from_value(document)
        .map_err(|error| format!("prompt suggestion settings: {error}"))?;
    Ok(SuggestionSetting { revision, document })
}

pub(super) fn compaction_setting(value: serde_json::Value) -> Result<CompactionSetting, String> {
    let revision = value
        .get("revision")
        .and_then(|value| value.as_str())
        .ok_or_else(|| "compaction settings response has no revision".to_string())?
        .to_owned();
    let document = value
        .get("document")
        .cloned()
        .ok_or_else(|| "compaction settings response has no document".to_string())?;
    let document = serde_json::from_value(document)
        .map_err(|error| format!("compaction settings: {error}"))?;
    Ok(CompactionSetting {
        revision,
        document,
        capacity: None,
    })
}

pub(super) fn runtime_calls(action: &RuntimeAction) -> Vec<(&'static str, serde_json::Value)> {
    match action {
        RuntimeAction::Install(name) => vec![("runtime.install", json!({"name": name}))],
        RuntimeAction::Configure { name, source, auto } => {
            let mut configure = json!({"name": name});
            if let Some(source) = source {
                configure["source"] = json!(source.as_str());
            }
            if let Some(auto) = auto {
                configure["auto"] = json!(auto);
            }
            vec![("runtime.configure", configure)]
        }
    }
}

#[cfg(all(test, unix))]
pub(super) const TEST_FEATURES: [&str; 4] = [
    "session.create",
    "session.history",
    "session.history.latestTurn",
    "session.input.pending.blockPresence",
];

#[cfg(all(test, unix))]
pub(super) async fn test_worker(
    features: &[&str],
) -> (
    Worker,
    mpsc::Receiver<Update>,
    std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
) {
    test_worker_answering(features, false, None, None, None, None, false).await
}

#[cfg(all(test, unix))]
pub(super) async fn test_worker_with_history(
    features: &[&str],
    pages: Vec<serde_json::Value>,
) -> (
    Worker,
    mpsc::Receiver<Update>,
    std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
) {
    test_worker_answering(
        features,
        false,
        None,
        Some(std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::VecDeque::from(pages),
        ))),
        None,
        None,
        false,
    )
    .await
}

#[cfg(all(test, unix))]
pub(super) async fn test_worker_answering(
    features: &[&str],
    fail_fork: bool,
    refuse_attach: Option<&str>,
    history: Option<
        std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<serde_json::Value>>>,
    >,
    branches: Option<serde_json::Value>,
    attach_default: Option<serde_json::Value>,
    fail_branches_once: bool,
) -> (
    Worker,
    mpsc::Receiver<Update>,
    std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
) {
    use rutis::host::CtxHost;
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let home = tempfile::tempdir().unwrap();
    let endpoint = home.path().join("daemon.sock");
    let listener = tokio::net::UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let options =
        Options::parse(["--home".into(), home.path().to_str().unwrap().to_owned()].into_iter())
            .unwrap();
    let advertised: Vec<String> = features
        .iter()
        .map(|feature| (*feature).to_owned())
        .collect();
    let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = std::sync::Arc::clone(&sent);
    let refuse_attach = refuse_attach.map(str::to_owned);
    let mut fail_branches_once = fail_branches_once;
    tokio::spawn(async move {
        let _home = home;
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(request) = serde_json::from_str::<serde_json::Value>(&line) else {
                return;
            };
            if request["method"] != "hello" {
                recorded.lock().unwrap().push(request.clone());
                if (request["method"] == "session.history"
                    || request["method"] == "session.history.display")
                    && let Some(page) = history
                        .as_ref()
                        .and_then(|history| history.lock().unwrap().pop_front())
                {
                    let reply = json!({"jsonrpc":"2.0","id":request["id"],"result":page});
                    if writer
                        .write_all(format!("{reply}\n").as_bytes())
                        .await
                        .is_err()
                    {
                        return;
                    }
                    continue;
                }
                if request["method"] == "session.fork" && fail_fork {
                    let reply = json!({"jsonrpc":"2.0","id":request["id"],"error":{
                        "code":-32603,"message":"the test daemon refuses the fork"
                    }});
                    if writer
                        .write_all(format!("{reply}\n").as_bytes())
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                if request["method"] == "settings.read" {
                    let reply = if request["params"]["source"] == "approval-review" {
                        json!({"jsonrpc":"2.0","id":request["id"],"error":{
                            "code":-32000,"message":"unknown settings source",
                            "data":{"appError":"settings_unknown_source"}
                        }})
                    } else {
                        json!({"jsonrpc":"2.0","id":request["id"],"error":{
                            "code":-32603,"message":"the test daemon refuses settings.read"
                        }})
                    };
                    if writer
                        .write_all(format!("{reply}\n").as_bytes())
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                if request["method"] == "session.detach" {
                    let reply = json!({"jsonrpc":"2.0","id":request["id"],"result":{}});
                    if writer
                        .write_all(format!("{reply}\n").as_bytes())
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                if request["method"] == "session.branches"
                    && let Some(branches) = &branches
                {
                    let reply = if fail_branches_once {
                        fail_branches_once = false;
                        json!({"jsonrpc":"2.0","id":request["id"],"error":{
                            "code":-32000,"message":"the test daemon lost the directory"
                        }})
                    } else {
                        json!({"jsonrpc":"2.0","id":request["id"],"result":branches})
                    };
                    if writer
                        .write_all(format!("{reply}\n").as_bytes())
                        .await
                        .is_err()
                    {
                        return;
                    }
                    continue;
                }
                if request["method"] == "session.attach" {
                    let refused = refuse_attach
                        .as_deref()
                        .is_some_and(|id| request["params"]["sessionId"] == id);
                    let reply = if refused {
                        json!({"jsonrpc":"2.0","id":request["id"],"error":{
                            "code":-32603,"message":"the test daemon refuses the attach"
                        }})
                    } else {
                        let mut result =
                            json!({"sequence":1,"model":{"providerId":"test","modelId":"test"}});
                        if let Some(default) = &attach_default {
                            result["defaultBranch"] = default.clone();
                        }
                        json!({"jsonrpc":"2.0","id":request["id"],"result":result})
                    };
                    if writer
                        .write_all(format!("{reply}\n").as_bytes())
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                continue;
            }
            let reply = json!({"jsonrpc":"2.0","id":request["id"],"result":{
                "instanceId":"earlier-test","serverVersion":"test","protocolVersion":4,
                "features":advertised,"daemonProfile":{"kind":"product"}
            }});
            if writer
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .is_err()
            {
                return;
            }
        }
    });
    let client = Client::connect(&dim_client::ConnectionConfig {
        endpoint,
        server: dim_client::Server {
            program: std::env::current_exe().unwrap(),
            embedded: false,
        },
        profile: None,
        client_kind: "cli",
        client_name: "dim-cli-test",
        protocol_version: 4,
    })
    .await
    .unwrap();
    let (updates, receiver) = mpsc::channel();
    let worker = Worker::new(options, client, updates, rutis::Ctx::root().unwrap());
    (worker, receiver, sent)
}

#[cfg(all(test, unix))]
pub(super) async fn test_worker_compaction(
    window: Option<f64>,
    catalog_window: Option<f64>,
) -> (
    Worker,
    mpsc::Receiver<Update>,
    std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
) {
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let home = tempfile::tempdir().unwrap();
    let endpoint = home.path().join("daemon.sock");
    let listener = tokio::net::UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let options =
        Options::parse(["--home".into(), home.path().to_str().unwrap().to_owned()].into_iter())
            .unwrap();
    let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = std::sync::Arc::clone(&sent);
    tokio::spawn(async move {
        let _home = home;
        let mut revision = 1u64;
        let mut document = json!({"default":"auto"});
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(request) = serde_json::from_str::<serde_json::Value>(&line) else {
                return;
            };
            let reply = match request["method"].as_str().unwrap_or("") {
                "hello" => {
                    let mut features = vec![
                        "session.create",
                        "session.history",
                        "settings.read",
                        "settings.update",
                    ];
                    if catalog_window.is_some() {
                        features.push("provider.catalog");
                    }
                    Some(json!({"jsonrpc":"2.0","id":request["id"],"result":{
                        "instanceId":"compaction-test","serverVersion":"test","protocolVersion":4,
                        "features":features,"daemonProfile":{"kind":"product"}
                    }}))
                }
                method => {
                    recorded.lock().unwrap().push(request.clone());
                    match method {
                        "settings.read" => {
                            revision += 1;
                            Some(json!({"jsonrpc":"2.0","id":request["id"],"result":{
                                "revision":format!("r{revision}"),"document":document
                            }}))
                        }
                        "settings.update" => {
                            if request["params"]["expectedRevision"].as_str().unwrap_or("")
                                == format!("r{revision}")
                            {
                                document = request["params"]["document"].clone();
                                revision += 1;
                                Some(json!({"jsonrpc":"2.0","id":request["id"],"result":{
                                    "revision":format!("r{revision}"),"document":document
                                }}))
                            } else {
                                Some(json!({"jsonrpc":"2.0","id":request["id"],"error":{
                                    "code":-32603,"message":"a stale revision conflicts"
                                }}))
                            }
                        }
                        "provider.catalog" => Some(json!({"jsonrpc":"2.0","id":request["id"],
                            "result":{"catalog":{"version":1,"models":[
                                {"id":request["params"]["modelId"],"name":"fixture",
                                 "capabilities":{"modalities":["text"],"toolCalling":true,
                                    "streaming":true,"structuredOutput":true,"vision":false,
                                    "audio":false,"reasoning":false,
                                    "contextWindow":catalog_window,"maxOutputTokens":8192}}
                            ],"disabledModelIds":[]}}})),
                        "session.context.usage" => Some(match window {
                            Some(window) => json!({"jsonrpc":"2.0","id":request["id"],
                                "result":{"contextWindow":window}}),
                            None => json!({"jsonrpc":"2.0","id":request["id"],"error":{
                                "code":-32601,"message":"unknown method"}}),
                        }),
                        "session.attach" => {
                            Some(json!({"jsonrpc":"2.0","id":request["id"],"result":{
                                "sequence":1,"model":{"providerId":"test","modelId":"test"}
                            }}))
                        }
                        "session.detach" => {
                            Some(json!({"jsonrpc":"2.0","id":request["id"],"result":{}}))
                        }
                        _ => None,
                    }
                }
            };
            let Some(reply) = reply else {
                continue;
            };
            if writer
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .is_err()
            {
                return;
            }
        }
    });
    let client = Client::connect(&dim_client::ConnectionConfig {
        endpoint,
        server: dim_client::Server {
            program: std::env::current_exe().unwrap(),
            embedded: false,
        },
        profile: None,
        client_kind: "cli",
        client_name: "dim-cli-test",
        protocol_version: 4,
    })
    .await
    .unwrap();
    let (updates, receiver) = mpsc::channel();
    let worker = Worker::new(options, client, updates, rutis::Ctx::root().unwrap());
    (worker, receiver, sent)
}
