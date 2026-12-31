use super::*;

impl Worker {
    pub(super) async fn list(&mut self) -> crate::Result<Vec<SessionSummary>> {
        self.client.typed("session.summaries", json!({})).await
    }

    pub(super) async fn model_of(&mut self, session_id: &str) -> crate::Result<ModelId> {
        let sessions = self.list().await?;
        sessions
            .into_iter()
            .find(|session| session.session_id == session_id)
            .map(|session| session.model)
            .ok_or_else(|| format!("Session {session_id} is absent from the catalog").into())
    }

    pub(super) async fn submit(&mut self, text: String, mode: &str) {
        let params = json!({
            "sessionId": self.session_id,
            "branchId": self.focus,
            "submissionId": uuid::Uuid::new_v4().to_string(),
            "text": text,
            "mode": mode,
        });
        let result = self.client.rpc("session.submit", params).await;
        self.report_value_warnings(&result);
        self.report_failure(result);
    }

    pub(super) fn report_warnings(&mut self, warnings: &[dim_agent_types::SubmitWarning]) {
        for warning in warnings {
            self.report(warning.message.clone(), true);
        }
    }

    pub(super) fn report_value_warnings(&mut self, result: &crate::Result<serde_json::Value>) {
        if let Ok(reply) = result {
            self.report_warnings(&crate::wire::warnings(reply));
        }
    }

    pub(super) async fn submit_draft(
        &mut self,
        mut parts: Vec<DraftPart>,
        mode: &str,
        submission_id: String,
    ) {
        if let Err(error) = prepare_draft(
            &mut self.client,
            &self.session_id,
            &mut parts,
            self.options.endpoint.is_some(),
            self.methods.contains("session.sources"),
        )
        .await
        {
            self.send(Update::DraftNotSent {
                parts,
                message: format!("{error}; not sent"),
            });
            return;
        }
        let key = SubmissionKey {
            session_id: self.session_id.clone(),
            branch_id: self.focus.clone(),
            submission_id,
        };
        match self.send_prepared(&key, &parts, mode).await {
            Delivery::Accepted => {}
            Delivery::Refused(message) => self.send(Update::DraftNotSent { parts, message }),
            Delivery::Unconfirmed(message) => self.report(message, true),
        }
    }

    pub(super) async fn send_prepared(
        &mut self,
        key: &SubmissionKey,
        parts: &[DraftPart],
        mode: &str,
    ) -> Delivery {
        let params = match key.params(&prepared_user(parts), mode) {
            Ok(params) => params,
            Err(error) => return Delivery::Refused(error.to_string()),
        };
        match self
            .client
            .typed::<crate::wire::SubmissionReceipt>("session.submit", params)
            .await
        {
            Ok(reply) => {
                self.report_warnings(&reply.warnings);
                Delivery::Accepted
            }
            Err(error) if refused(error.as_ref()) => Delivery::Refused(error.to_string()),
            Err(error) => Delivery::Unconfirmed(error.to_string()),
        }
    }

    pub(super) async fn deliver_draft(
        &mut self,
        draft: &PreparedDraft,
        reconcile: bool,
    ) -> Delivery {
        let key = &draft.key;
        if self.session_id != key.session_id || self.focus != key.branch_id {
            let message = "The centre moved before the command ran; the draft was kept".to_owned();
            return if reconcile {
                Delivery::Unconfirmed(message)
            } else {
                Delivery::Refused(message)
            };
        }
        if reconcile {
            match key.accepted(&mut self.client).await {
                Ok(true) => return Delivery::Accepted,
                Ok(false) => {}
                Err(error) => return Delivery::Unconfirmed(error.to_string()),
            }
        }
        if self
            .task_history
            .get(&self.focus)
            .is_some_and(|h| h.error.is_some())
        {
            return Delivery::Refused(
                "Conversation state could not be read; retry the read before submitting".into(),
            );
        }
        self.send_prepared(key, &draft.parts, draft.mode.as_str())
            .await
    }

    pub(super) fn typed_command(&mut self, command: Command) -> Option<Command> {
        const KEPT: &str = "The centre moved before the command ran; the draft was kept";
        let (origin, line, draft, cancelled) = match &command {
            Command::Submit {
                text,
                line,
                session,
                ..
            } => (
                session,
                Some(line),
                Some(vec![DraftPart::Text(text.clone())]),
                KEPT,
            ),
            Command::SubmitDraft {
                parts,
                line,
                session,
                ..
            } => (session, Some(line), Some(parts.clone()), KEPT),
            Command::Goal {
                line,
                session,
                draft,
                ..
            } => (
                session,
                Some(line),
                Some(vec![DraftPart::Text(draft.clone())]),
                KEPT,
            ),
            Command::Loop {
                line,
                session,
                draft,
                ..
            } => (
                session,
                Some(line),
                Some(vec![DraftPart::Text(draft.clone())]),
                KEPT,
            ),
            Command::Configure {
                text,
                line,
                session,
            } => (
                session,
                Some(line),
                Some(vec![DraftPart::Text(text.clone())]),
                KEPT,
            ),
            Command::Compact { line, session, .. } => (
                session,
                Some(line),
                None,
                "The centre moved before /compact ran; nothing was compacted",
            ),
            Command::Usage { line, session } => (
                session,
                Some(line),
                None,
                "The centre moved before /usage ran; no report was printed",
            ),
            Command::Copy { line, session } => (
                session,
                Some(line),
                None,
                "The centre moved before /copy ran; nothing was copied",
            ),
            Command::Earlier { line, session, .. } => (
                session,
                Some(line),
                None,
                "The centre moved before /earlier ran; nothing was loaded",
            ),
            Command::SetPermission { session, line, .. } => (
                session,
                Some(line),
                None,
                "The session or line moved before the permission change ran; nothing was changed",
            ),
            Command::SetToolMode { session, .. } => (
                session,
                None,
                None,
                "The session moved before the tool mode change ran; nothing was changed",
            ),
            Command::Stop { session, .. } => (
                session,
                None,
                None,
                "The session moved before the stop ran; nothing was stopped",
            ),
            Command::SubmitNow { session, .. } => {
                (session, None, None, "The session moved before the send ran")
            }
            Command::ShellRun { line, session, .. } => (
                session,
                Some(line),
                None,
                "The centre moved before the shell command ran; nothing was run",
            ),
            _ => return Some(command),
        };
        let now = match &command {
            Command::Usage { .. } | Command::SetPermission { .. } => &self.default_branch,
            _ => &self.focus,
        };
        if self.typed_at(origin) && line.is_none_or(|line| line.is_empty() || line == now) {
            return Some(command);
        }
        match &command {
            Command::SubmitDraft {
                parts,
                mode,
                preparation: Some(_),
                session: Origin::Session(session),
                line,
                ..
            } => {
                self.send(Update::RemoteDraftPrepared {
                    session: session.clone(),
                    line: line.clone(),
                    mode: *mode,
                    parts: parts.clone(),
                    error: Some(cancelled.into()),
                });
            }
            Command::SubmitNow { .. } => self.send(Update::Stopped {
                error: Some(cancelled.into()),
            }),
            Command::ShellRun { run_id, .. } => self.send(Update::ShellDone {
                run_id: run_id.clone(),
                result: Err(cancelled.into()),
            }),
            _ => match draft {
                Some(parts) => self.send(Update::DraftNotSent {
                    parts,
                    message: cancelled.into(),
                }),
                None => self.send(Update::Notice(cancelled.into())),
            },
        };
        None
    }

    pub(super) fn typed_at(&self, origin: &Origin) -> bool {
        match origin {
            Origin::Home => self.session_id.is_empty(),
            Origin::Session(session) => session == &self.session_id,
        }
    }

    pub(super) async fn command(&mut self, command: Command) -> crate::Result<()> {
        match command {
            Command::Submit { text, mode, .. } => self.submit(text, mode.as_str()).await,
            Command::DeliverDraft { draft, reconcile } => {
                let result = self.deliver_draft(&draft, reconcile).await;
                self.send(Update::DraftDelivery {
                    id: draft.key.submission_id.clone(),
                    result,
                });
            }
            Command::SubmitDraft {
                parts,
                mode,
                submission_id,
                ..
            } => self.submit_draft(parts, mode.as_str(), submission_id).await,
            Command::FocusLine(line) => self.focus_line(line).await,
            Command::CloseSide => {
                self.side = None;
                self.publish();
            }
            Command::SetDefaultLine {
                session_id,
                projection_id,
                branch_id,
            } => {
                self.set_default_line(session_id, projection_id, branch_id)
                    .await;
            }
            Command::EndLine {
                session_id,
                projection_id,
                branch_id,
            } => {
                if branch_id == ROOT_BRANCH_ID {
                    self.send(Update::Notice(
                        "main is the session itself; a line ends, main does not".into(),
                    ));
                } else if !self.attached(&session_id, projection_id) {
                    self.send(Update::Notice(
                        "Session attachment changed; reopen the lines before ending one".into(),
                    ));
                } else {
                    let result = self
                        .client
                        .rpc(
                            "session.branch_end",
                            json!({"sessionId": self.session_id, "branchId": branch_id}),
                        )
                        .await;
                    self.report_failure(result);
                }
            }
            Command::OpenLine {
                session_id,
                projection_id,
                parent,
                at,
                prompt,
                title,
            } => {
                #[derive(Serialize)]
                #[serde(rename_all = "camelCase")]
                struct BranchCreateParams<'a> {
                    session_id: &'a str,
                    parent_branch_id: &'a str,
                    at: u64,
                    prompt: &'a str,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    title: Option<&'a str>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    creation_key: Option<String>,
                }
                #[derive(Deserialize)]
                struct Opened {
                    branch: OpenedBranch,
                    #[serde(default)]
                    warnings: Vec<dim_agent_types::SubmitWarning>,
                }
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct OpenedBranch {
                    branch_id: String,
                    #[serde(default)]
                    parent_branch_id: Option<String>,
                    #[serde(default)]
                    branch_point: Option<u64>,
                    #[serde(default)]
                    title: Option<String>,
                }
                if !self.attached(&session_id, projection_id) {
                    self.send(Update::Notice(
                        "Session attachment changed; pick the message again".into(),
                    ));
                    return Ok(());
                }
                let title = title.as_deref().filter(|_| {
                    self.client
                        .offers(crate::model::session::BRANCH_CREATE_TITLE_FEATURE)
                });
                let creation_key = self
                    .client
                    .offers(crate::model::session::BRANCH_CREATE_KEY_FEATURE)
                    .then(|| uuid::Uuid::new_v4().to_string());
                let params = serde_json::to_value(BranchCreateParams {
                    session_id: &self.session_id,
                    parent_branch_id: &parent,
                    at,
                    prompt: &prompt,
                    title,
                    creation_key,
                })?;
                let opened = self
                    .client
                    .typed::<Opened>("session.branch_create", params)
                    .await;
                if let Ok(opened) = &opened {
                    self.report_warnings(&opened.warnings);
                    let purpose = prompt.lines().next().unwrap_or_default().trim().to_owned();
                    let reply_title = opened
                        .branch
                        .title
                        .as_deref()
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .map(str::to_owned);
                    let entry = dim_client::wire::BranchEntry {
                        title: reply_title.or_else(|| title.map(str::to_owned)),
                        purpose: (!purpose.is_empty()).then_some(purpose),
                        cut_messages: None,
                        end: None,
                        branch_id: opened.branch.branch_id.clone(),
                        parent_branch_id: opened
                            .branch
                            .parent_branch_id
                            .clone()
                            .or_else(|| Some(parent.clone())),
                        branch_point: opened.branch.branch_point.or(Some(at)),
                        state: "open".into(),
                        head: 0,
                    };
                    self.projection.directory(&entry);
                    if let Some(directory) = &mut self.directory {
                        directory.branches.push(entry);
                    }
                    self.discover_branch(&opened.branch.branch_id);
                    self.line_projection(&opened.branch.branch_id);
                    self.side = Some(opened.branch.branch_id.clone());
                    self.publish();
                }
                if let Err(error) = opened
                    && !self.reportable(
                        crate::projection::report::Captured::observed(
                            crate::projection::report::Operation::BranchCreate,
                            dim_client::app_error(&error),
                            error.to_string(),
                        ),
                        true,
                    )
                {
                    self.send(Update::Notice(error.to_string()));
                }
            }
            Command::Fork {
                session_id,
                projection_id,
                at,
            } => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct Forked {
                    session_id: String,
                }
                if !self.attached(&session_id, projection_id) {
                    self.send(Update::Notice(
                        "Session attachment changed; pick the message again".into(),
                    ));
                    self.send(Update::ForkFailed);
                    return Ok(());
                }
                let forked = self
                    .client
                    .typed::<Forked>(
                        "session.fork",
                        json!({"sessionId": self.session_id, "at": at}),
                    )
                    .await;
                match forked {
                    Ok(forked) => {
                        self.attach(forked.session_id, SwitchKind::Forked, true)
                            .await?
                    }
                    Err(error) => {
                        if !self.reportable(
                            crate::projection::report::Captured::observed(
                                crate::projection::report::Operation::SessionFork,
                                dim_client::app_error(&error),
                                error.to_string(),
                            ),
                            true,
                        ) {
                            self.send(Update::Notice(error.to_string()));
                        }
                        self.send(Update::ForkFailed);
                    }
                }
            }
            Command::Stop { line, .. } => {
                let params = json!({
                    "sessionId": self.session_id,
                    "branchId": line,
                    "reason": crate::model::view::INTERRUPT_REASON,
                });
                let result = self.client.rpc("session.stop", params).await;
                self.report_failure(result);
            }
            Command::SubmitNow { line, .. } => {
                let params = json!({
                    "sessionId": self.session_id,
                    "branchId": line,
                    "reason": crate::model::view::INTERRUPT_REASON,
                });
                let error = self
                    .client
                    .rpc("session.stop", params)
                    .await
                    .err()
                    .map(|error| error.to_string());
                self.send(Update::Stopped { error });
            }
            Command::RetryApproval {
                request_id,
                branch_id,
            } => {
                self.read_member_approval(&branch_id, &request_id, false)
                    .await?;
            }
            Command::Approval {
                request_id,
                branch_id,
                allow,
                remember,
                grant,
            } => {
                let matching_approval = self.projection.approvals().into_iter().find(|approval| {
                    approval.request_id == request_id && approval.branch_id == branch_id
                });
                let is_member = matching_approval.as_ref().is_some_and(|approval| {
                    approval.tool_name == dim_agent_types::MEMBER_APPROVAL_ALLOW
                });
                if allow && is_member {
                    self.read_member_approval(&branch_id, &request_id, true)
                        .await?;
                    return Ok(());
                }
                let is_resource_request = matching_approval.as_ref().is_some_and(|approval| {
                    approval.tool_name
                        == dim_agent_capabilities::workspace_tools::REQUEST_RESOURCE_ACCESS_TOOL
                });
                let mut grant_scope: Option<&'static str> = None;
                if allow && let Some(grant) = grant {
                    let allowed = if is_resource_request {
                        true
                    } else {
                        let envs_supported = self.client.offers("session.create.envs")
                            || self
                                .methods
                                .iter()
                                .any(|method| method == "session.env.get");
                        matching_approval.as_ref().is_some_and(|approval| {
                            crate::is_verified_local_approval(
                                approval.env.as_deref(),
                                envs_supported,
                            )
                        })
                    };
                    if allowed {
                        grant_scope = Some(match grant.scope {
                            crate::model::session::GrantScope::Session => "session",
                            crate::model::session::GrantScope::Workspace => "workspace",
                        });
                    } else {
                        self.send(Update::Toast(
                            "Session file grants apply only to local environment approvals.".into(),
                        ));
                    }
                }
                if allow && remember {
                    let rule = self
                        .projection
                        .approval_always(&branch_id, &request_id)
                        .as_deref()
                        .and_then(|command| permission::proposed(command, ""));
                    let notice = match rule {
                        Some(rule) => {
                            match permission::add_rule(&mut self.client, rule.clone()).await {
                                Ok(permission::Added::Added(_)) => {
                                    format!("Rule saved: {}", permission::describe(&rule))
                                }
                                Ok(permission::Added::Present) => {
                                    format!("Rule already present: {}", permission::describe(&rule))
                                }
                                Err(error) => format!("Rule not saved ({error}); allowed once"),
                            }
                        }
                        None => "No matching rule for this call; allowed once".to_owned(),
                    };
                    self.send(Update::Notice(notice));
                }
                let decision = if allow {
                    ApprovalDecision::Allow
                } else {
                    ApprovalDecision::Deny
                };
                let mut params = json!({
                    "sessionId": self.session_id,
                    "branchId": branch_id,
                    "requestId": request_id,
                    "decision": decision,
                });
                if let Some(scope) = grant_scope {
                    params["grantScope"] = json!(scope);
                }
                let result = self.client.rpc("approval.respond", params).await;
                if self.report_failure(result) {
                    self.projection.remove_approval(&branch_id, &request_id);
                    self.changed();
                }
            }
            Command::NewSession => {
                self.home().await;
                self.send(Update::NewSessionDone);
            }
            Command::DeleteSession { session_id, name } => {
                let outcome = self.delete_session(&session_id).await;
                let shown = session_id == self.session_id;
                if shown && outcome.ends_session() {
                    self.home().await;
                }
                self.send(Update::Deleted(DeleteReply {
                    session_id,
                    name,
                    outcome,
                }));
            }
            Command::Resume(session_id) => {
                self.attach(session_id.clone(), SwitchKind::Resumed, true)
                    .await?;
                if let Some(preset) = self.options.permission
                    && self.client.supports(&permission::PRESET_METHODS)
                {
                    let branch = self.default_branch.clone();
                    if let Err(error) =
                        permission::select(&mut self.client, &session_id, &branch, preset).await
                    {
                        self.send(Update::Notice(format!(
                            "The permission preset was not applied: {error}"
                        )));
                    }
                }
            }
            Command::ListSessions {
                id,
                query,
                cursor,
                show_acp,
                scope,
            } => {
                self.cancel_catalog().await?;
                let paged = self.client.offers("session.catalog");
                let (method, params) = if paged {
                    let mut params = json!({"limit":50,"query":query,"withPreview":true});
                    if show_acp && self.client.offers("session.catalog.origins") {
                        params["withAcpSessions"] = json!(true);
                        if self.client.offers("session.catalog.acpHistory") {
                            params["withAcpHistory"] = json!(true);
                        }
                    }
                    if let Some(cwd) = self.scope_cwd(&scope) {
                        params["cwd"] = cwd;
                    }
                    if let Some(cursor) = cursor {
                        params["cursor"] = cursor.into();
                    }
                    ("session.catalog", params)
                } else {
                    ("session.summaries", json!({}))
                };
                match self.client.send(method, params).await {
                    Ok(request) => {
                        self.catalog_request = Some((request, id, paged, scope, show_acp))
                    }
                    Err(error) => self.send(Update::Sessions {
                        id,
                        paged,
                        result: Err(error.to_string()),
                    }),
                }
            }
            Command::FindRepository { picker } => {
                let usable = self.client.offers("session.catalog.workspaces")
                    || !self.client.offers("session.catalog");
                if usable {
                    let cwd = self.options.workspace().as_str().to_owned();
                    if self.client.offers(native_files::WORKTREES) {
                        let params = serde_json::to_value(native_files::Worktrees { cwd })?;
                        self.repository_request = self
                            .client
                            .send(native_files::WORKTREES, params)
                            .await
                            .ok()
                            .map(|id| (id, picker));
                    } else if self.options.endpoint.is_none() {
                        let updates = self.updates.clone();
                        tokio::spawn(async move {
                            let workspaces = repository_workspaces(&cwd).await;
                            if !workspaces.is_empty() {
                                let _ = updates
                                    .send(Update::RepositoryWorkspaces { picker, workspaces });
                            }
                        });
                    }
                }
            }
            Command::ListActiveSessions { id } => {
                if !self.client.offers("session.active") {
                    self.active_sessions_request = None;
                    self.send(Update::ActiveSessions {
                        id,
                        result: Err(crate::model::session::ActiveSessionsError::Unsupported),
                    });
                } else {
                    #[derive(Serialize)]
                    struct Empty {}
                    match self
                        .client
                        .send("session.active", serde_json::to_value(Empty {})?)
                        .await
                    {
                        Ok(request) => self.active_sessions_request = Some((request, id)),
                        Err(error) => self.send(Update::ActiveSessions {
                            id,
                            result: Err(crate::model::session::ActiveSessionsError::Failed(
                                error.to_string(),
                            )),
                        }),
                    }
                }
            }
            Command::CloseSessions => {
                self.repository_request = None;
                self.active_sessions_request = None;
                self.cancel_catalog().await?;
            }
            Command::Usage { line, .. } => {
                self.request_context(true, &line).await;
                if self
                    .model
                    .as_ref()
                    .is_some_and(|model| model.provider_id == DIM_OAUTH_ID)
                {
                    let usage = self.account_usage(DIM_OAUTH_ID).await;
                    self.send(Update::UsageReport(usage));
                }
            }
            Command::Compact { line, focus, .. } => self.compact(&line, focus.as_deref()).await,
            Command::Report(request) => self.report_request(request).await,
            Command::Copy { .. } => {
                let text = match self.last_assistant_message().await {
                    Ok(Some(text)) => text,
                    Ok(None) => {
                        self.send(Update::Notice("No assistant message to copy.".into()));
                        return Ok(());
                    }
                    Err(error) => {
                        self.report(error.to_string(), true);
                        return Ok(());
                    }
                };
                if let Some(writer) = crate::media::clipboard::native_writer() {
                    let written = tokio::task::spawn_blocking(move || {
                        crate::media::clipboard::write_native(writer, &text)
                    })
                    .await;
                    let notice = if written.is_ok_and(|result| result.is_ok()) {
                        "Copied the last assistant message as Markdown."
                    } else {
                        "Could not copy: clipboard unavailable."
                    };
                    self.send(Update::Notice(notice.into()));
                } else {
                    self.send(Update::CopyToTerminal(text));
                }
            }
            Command::Export(format) => {
                let extension = match format {
                    crate::commands::export::Format::Markdown => "md",
                    crate::commands::export::Format::Json => "json",
                };
                let directory = match std::env::current_dir() {
                    Ok(directory) => directory,
                    Err(error) => {
                        self.report(error.to_string(), true);
                        return Ok(());
                    }
                };
                let path = directory.join(format!("session-{}.{extension}", uuid::Uuid::new_v4()));
                match crate::commands::export::write(
                    &mut self.client,
                    &self.session_id,
                    format,
                    Some(&path),
                )
                .await
                {
                    Ok(()) => self.send(Update::Exported { format, path }),
                    Err(error) => self.report(error.to_string(), true),
                }
            }
            Command::Rename(title) => self.rename(title).await,
            Command::Earlier {
                line, report_start, ..
            } => {
                self.earlier(&line, report_start);
                if self.earlier_view() == Earlier::Reading {
                    self.publish();
                }
            }
            Command::Goal { request, .. } => self.goal(request).await,
            Command::Loop { request, .. } => self.loop_command(request).await,
            Command::CheckUpdate if self.options.endpoint.is_some() => {
                self.send(Update::UpgradeChecked(Err(
                    crate::commands::sharing::unavailable("/update"),
                )));
            }
            Command::CheckUpdate => {
                let updates = self.updates.clone();
                let managed = self.options.server.is_none()
                    && (self.client.offers("daemon.shutdown.drain")
                        || self.client.offers("daemon.shutdown.ifIdle"));
                tokio::spawn(async move {
                    let mut checked = update::check(env!("CARGO_PKG_VERSION")).await;
                    if let Ok(Some(offer)) = &mut checked {
                        offer.direct &= managed;
                    }
                    let _ = updates.send(Update::UpgradeChecked(checked));
                });
            }
            Command::ToggleWeb if self.options.endpoint.is_some() => {
                self.report(crate::commands::sharing::unavailable("/web"), true);
            }
            Command::ToggleWeb => {
                let result: crate::Result<WebToggled> =
                    self.client.typed("web.toggle", json!({})).await;
                match result {
                    Ok(mut state) => {
                        let url = state.url.take().map(|url| self.web_url(&url));
                        let browser = state.enabled
                            && state.open
                            && url.as_deref().is_some_and(crate::commands::browser::open);
                        state.url = url.map(|mut url| {
                            if browser && let Some(fragment) = url.find('#') {
                                url.truncate(fragment);
                            }
                            url
                        });
                        self.send(Update::Web {
                            enabled: state.enabled,
                            open: state.open,
                            url: state.url,
                        });
                    }
                    Err(error) => {
                        let executable = crate::commands::update::launch_exe().unwrap_or_default();
                        self.send(Update::Notice(
                            match client::web_hint(&error, &executable, &self.options.home) {
                                Some((problem, fix)) => format!("{problem}. {fix}."),
                                None => format!("Web: {error}"),
                            },
                        ));
                    }
                }
            }
            Command::ListModels => {
                self.send_models(String::new(), None, 1).await;
                self.read_model_policy(false).await;
            }
            Command::QueryModels { query, after } => {
                self.send_models(query, after, 1).await;
            }
            Command::ReadToolMode => self.read_tool_mode().await,
            Command::ListEnvironments => {
                let session = self.fetch_session_envs().await;
                let available = self.fetch_available_envs().await;
                self.send(Update::EnvironmentsPanel { session, available });
            }
            Command::EnvSetDefault { target } => {
                if self.session_id.is_empty() {
                    self.send(Update::Notice(
                        "Start or resume a session before switching its default environment".into(),
                    ));
                } else if !self.methods.contains("session.env.set_default") {
                    self.send(Update::Notice(
                        "This session does not support switching execution environments".into(),
                    ));
                } else {
                    let params = serde_json::to_value(SessionEnvTargetRequest {
                        session_id: &self.session_id,
                        target: &target,
                    })
                    .expect("env request serializes");
                    match self
                        .client
                        .typed::<SessionEnvsWire>("session.env.set_default", params)
                        .await
                    {
                        Ok(reply) => {
                            let session: crate::model::session::SessionEnvs = reply.into();
                            self.send(Update::SessionEnvironments(Some(session.clone())));
                            let available = self.fetch_available_envs().await;
                            self.send(Update::EnvironmentsPanel {
                                session: Some(session),
                                available,
                            });
                        }
                        Err(error) => {
                            self.send(Update::Notice(format!("env: {error}")));
                        }
                    }
                }
            }
            Command::EnvAttach {
                target,
                make_default,
            } => {
                if self.session_id.is_empty() {
                    self.send(Update::Notice(
                        "Start or resume a session before attaching an environment".into(),
                    ));
                } else if !self.methods.contains("session.env.attach") {
                    self.send(Update::Notice(
                        "This session does not support attaching execution environments".into(),
                    ));
                } else {
                    let params = serde_json::to_value(SessionEnvAttachRequest {
                        session_id: &self.session_id,
                        target: Some(&target),
                        cwd: None,
                        make_default,
                        owner: false,
                        provision: None,
                    })
                    .expect("env attach request serializes");
                    match self
                        .client
                        .typed::<SessionEnvsWire>("session.env.attach", params)
                        .await
                    {
                        Ok(reply) => {
                            let session: crate::model::session::SessionEnvs = reply.into();
                            self.send(Update::SessionEnvironments(Some(session.clone())));
                            let available = self.fetch_available_envs().await;
                            self.send(Update::EnvironmentsPanel {
                                session: Some(session),
                                available,
                            });
                        }
                        Err(error) => {
                            self.send(Update::Notice(format!("env: {error}")));
                        }
                    }
                }
            }
            Command::EnvConnectE2b { make_default } => {
                if self.session_id.is_empty() {
                    self.send(Update::Notice(
                        "Start or resume a session before creating an E2B sandbox".into(),
                    ));
                } else if !self.methods.contains("session.env.attach") {
                    self.send(Update::Notice(
                        "This session does not support attaching execution environments".into(),
                    ));
                } else if !self.client.offers("session.env.provision.e2b") {
                    self.send(Update::Notice(
                        "This daemon does not support server-side E2B session provisioning; upgrade the daemon".into(),
                    ));
                } else {
                    let attach_params = serde_json::to_value(SessionEnvAttachRequest {
                        session_id: &self.session_id,
                        target: None,
                        cwd: None,
                        make_default,
                        owner: true,
                        provision: Some("e2b"),
                    })
                    .expect("env attach request serializes");
                    match self
                        .client
                        .typed::<SessionEnvsWire>("session.env.attach", attach_params)
                        .await
                    {
                        Ok(reply) => {
                            let session: crate::model::session::SessionEnvs = reply.into();
                            self.send(Update::SessionEnvironments(Some(session.clone())));
                            let available = self.fetch_available_envs().await;
                            self.send(Update::EnvironmentsPanel {
                                session: Some(session),
                                available,
                            });
                        }
                        Err(error) => {
                            self.send(Update::Notice(format!("env: {error}")));
                            let session = self.fetch_session_envs().await;
                            let available = self.fetch_available_envs().await;
                            self.send(Update::EnvironmentsPanel { session, available });
                        }
                    }
                }
            }
            Command::EnvDetach { target } => {
                if self.session_id.is_empty() {
                    self.send(Update::Notice(
                        "No active session to detach an environment from".into(),
                    ));
                } else if !self.methods.contains("session.env.detach") {
                    self.send(Update::Notice(
                        "This session does not support detaching execution environments".into(),
                    ));
                } else {
                    let params = serde_json::to_value(SessionEnvTargetRequest {
                        session_id: &self.session_id,
                        target: &target,
                    })
                    .expect("env detach request serializes");
                    match self
                        .client
                        .typed::<SessionEnvsWire>("session.env.detach", params)
                        .await
                    {
                        Ok(reply) => {
                            let session: crate::model::session::SessionEnvs = reply.into();
                            self.send(Update::SessionEnvironments(Some(session.clone())));
                            let available = self.fetch_available_envs().await;
                            self.send(Update::EnvironmentsPanel {
                                session: Some(session),
                                available,
                            });
                        }
                        Err(error) => {
                            self.send(Update::Notice(format!("env: {error}")));
                        }
                    }
                }
            }
            Command::SetToolMode { mode, .. } => {
                if self.session_id.is_empty() {
                    match configure::save_tool_mode(&self.options.home, &mode) {
                        None => {
                            let available = self.tool_modes();
                            self.send(Update::ToolMode {
                                effective: mode.clone(),
                                mode,
                                available,
                                saved: false,
                            });
                        }
                        Some(error) => {
                            self.send(Update::Notice(format!("Tool mode not saved: {error}")));
                        }
                    }
                } else if self.client.supports(&["session.tool_mode"]) {
                    let params = json!({"sessionId": self.session_id, "mode": mode});
                    match self
                        .client
                        .typed::<ToolModeState>("session.tool_mode.update", params)
                        .await
                    {
                        Ok(state) => self.send(Update::ToolMode {
                            mode: state.mode,
                            effective: state.effective,
                            available: self.tool_modes(),
                            saved: true,
                        }),
                        Err(error) => {
                            self.send(Update::Notice(format!("tool mode: {error}")));
                            self.read_tool_mode().await;
                        }
                    }
                }
            }
            Command::ReadIsolation => {
                if self.client.supports(&["settings.read", "settings.update"]) {
                    self.read_isolation().await;
                    self.report_sandbox_backend().await;
                } else {
                    self.send(Update::Isolation(Err(
                        "This daemon does not support execution settings".into(),
                    )));
                }
            }
            Command::SaveIsolation {
                expected_revision,
                sandbox,
                network,
            } => {
                self.save_isolation(expected_revision, sandbox, network)
                    .await;
            }
            Command::ReadAutoReview => {
                self.read_auto_review().await;
            }
            Command::SaveAutoReview {
                expected_revision,
                model,
                decision_model,
            } => {
                self.save_auto_review(expected_revision, model, decision_model)
                    .await;
            }
            Command::Suggest { turn_id } => {
                let offered = match self.suggestion_methods {
                    Some(offered) => offered,
                    None => {
                        let offered = self.suggestion_offered().await;
                        self.suggestion_methods = Some(offered);
                        offered
                    }
                };
                if offered {
                    #[derive(Deserialize)]
                    struct Reply {
                        #[serde(default)]
                        reason: Option<String>,
                    }
                    let reply = self
                        .client
                        .typed::<Reply>(
                            "session.suggestion.request",
                            json!({"sessionId": self.session_id, "turnId": turn_id}),
                        )
                        .await;
                    if let Ok(reply) = reply
                        && reply.reason.as_deref() == Some("throttled")
                        && !self.suggestion_throttle_noted
                    {
                        self.suggestion_throttle_noted = true;
                        self.send(Update::SuggestionThrottled);
                    }
                }
            }
            Command::SuggestionRespond { turn_id, accept } => {
                let action = if accept { "accept" } else { "dismiss" };
                let _ = self
                    .client
                    .rpc(
                        "session.suggestion.respond",
                        json!({
                            "sessionId": self.session_id,
                            "turnId": turn_id,
                            "action": action,
                        }),
                    )
                    .await;
            }
            Command::ReadSuggestionSetting => {
                if !self.client.supports(&["settings.read", "settings.update"]) {
                    self.send(Update::SuggestionSetting(Err(
                        "This daemon does not support prompt suggestions".into(),
                    )));
                } else {
                    let result = self
                        .client
                        .typed(
                            "settings.read",
                            json!({"source": "prompt-suggestion", "scope": "user"}),
                        )
                        .await
                        .map_err(|error| error.to_string())
                        .and_then(suggestion_setting);
                    self.send(Update::SuggestionSetting(result));
                }
            }
            Command::SaveSuggestionSetting {
                expected_revision,
                enabled,
                max_chars,
                max_unused,
            } => {
                let result = self
                    .client
                    .typed(
                        "settings.update",
                        json!({
                            "source": "prompt-suggestion",
                            "scope": "user",
                            "expectedRevision": expected_revision,
                            "document": {"enabled": enabled, "maxChars": max_chars, "maxUnused": max_unused},
                        }),
                    )
                    .await
                    .map_err(|error| error.to_string())
                    .and_then(suggestion_setting);
                self.send(Update::SuggestionSetting(result));
            }
            Command::ReadCompactionSetting => {
                if !self.client.supports(&["settings.read", "settings.update"]) {
                    self.send(Update::CompactionRead(Err(
                        "This daemon does not support compaction settings".into(),
                    )));
                } else {
                    let result = self
                        .client
                        .typed(
                            "settings.read",
                            json!({"source": "compaction", "scope": "user"}),
                        )
                        .await
                        .map_err(|error| error.to_string())
                        .and_then(compaction_setting);
                    let result = match result {
                        Ok(mut setting) => {
                            if let Some(model) = self.model.as_ref() {
                                let provider_id = model.provider_id.clone();
                                let model_id = model.model_id.clone();
                                setting.capacity =
                                    self.compaction_window(&provider_id, &model_id).await;
                            }
                            Ok(setting)
                        }
                        Err(error) => Err(error),
                    };
                    self.send(Update::CompactionRead(result));
                }
            }
            Command::SaveCompactionSetting {
                expected_revision,
                document,
                provider_id,
                model_id,
                entry,
            } => {
                let capacity = self.compaction_window(&provider_id, &model_id).await;
                let raised = match (entry, capacity) {
                    (Some(spec), Some(context_window)) => {
                        match dim_agent_types::compaction_settings::shape_compaction_window(
                            spec,
                            context_window,
                        ) {
                            dim_agent_types::compaction_settings::ShapedWindow::Shaped {
                                tokens,
                                raised_from: Some(configured),
                            } => Some((configured, tokens)),
                            _ => None,
                        }
                    }
                    _ => None,
                };
                let result = self
                    .client
                    .typed(
                        "settings.update",
                        json!({
                            "source": "compaction",
                            "scope": "user",
                            "expectedRevision": expected_revision,
                            "document": document,
                        }),
                    )
                    .await
                    .map_err(|error| error.to_string())
                    .and_then(compaction_setting);
                let result = match result {
                    Ok(mut setting) => {
                        setting.capacity = capacity;
                        Ok(setting)
                    }
                    Err(error) => Err(error),
                };
                self.send(Update::CompactionWrite { result, raised });
            }
            Command::ReadPromptSettings => {
                let result = if self.client.supports(&["settings.read", "settings.update"]) {
                    self.client
                        .typed(
                            "settings.read",
                            json!({"source": "prompts", "scope": "user"}),
                        )
                        .await
                        .map_err(|error| error.to_string())
                } else {
                    Err("This daemon does not provide prompt overrides".into())
                };
                self.send(Update::PromptSettings {
                    result,
                    field: None,
                    request: None,
                });
            }
            Command::SavePromptSetting {
                field,
                text,
                revision,
                request,
            } => {
                let result = self.write_prompt(field, Some(&text), &revision).await;
                self.send(Update::PromptSettings {
                    result,
                    field: Some(field),
                    request: Some(request),
                });
            }
            Command::ResetPromptSetting {
                field,
                revision,
                request,
            } => {
                let result = self.write_prompt(field, None, &revision).await;
                self.send(Update::PromptSettings {
                    result,
                    field: Some(field),
                    request: Some(request),
                });
            }
            Command::ReadModelPolicy => self.read_model_policy(false).await,
            Command::SetModelPolicy {
                expected_revision,
                policy,
            } => {
                let result = self
                    .client
                    .rpc(
                        "collaboration.set_model_policy",
                        json!({"expectedRevision": expected_revision, "policy": policy}),
                    )
                    .await;
                match result {
                    Ok(_) => self.read_model_policy(true).await,
                    Err(error)
                        if client::app_error(&error)
                            == Some("collaboration_model_policy_conflict") =>
                    {
                        self.send(Update::ModelPolicy(ModelPolicyUpdate::Conflict));
                    }
                    Err(error) => self.send(Update::ModelPolicy(ModelPolicyUpdate::Failed(
                        error.to_string(),
                    ))),
                }
            }
            Command::ClearModelPreferences {
                query,
                batches,
                provider_id,
                model_id,
                expected_version,
            } => {
                let result = clear_model_preferences(
                    &mut self.client,
                    &provider_id,
                    &model_id,
                    expected_version,
                )
                .await;
                self.send_models(query, None, batches).await;
                self.send(Update::Notice(match result {
                    Ok(()) => {
                        "Saved model preferences cleared; select the model to adopt its defaults"
                            .into()
                    }
                    Err(error) => error.to_string(),
                }));
            }
            Command::SetPermission { change, .. } => {
                let result = if self.session_id.is_empty() {
                    Ok(dim_agent_types::PermissionPolicy {
                        preset: change.resolve(
                            self.options
                                .permission
                                .unwrap_or(dim_agent_types::PermissionPreset::WorkspaceWrite),
                            self.auto_review_supported,
                        ),
                        ..Default::default()
                    })
                } else {
                    let session_id = self.session_id.clone();
                    permission::select_preset(
                        &mut self.client,
                        &session_id,
                        &self.default_branch,
                        change,
                        self.auto_review_supported,
                    )
                    .await
                    .map_err(|error| error.to_string())
                };
                if let Ok(policy) = &result {
                    self.options.permission = Some(policy.preset);
                    self.send(Update::PermissionSelected(policy.preset));
                }
                self.permissions_pending = false;
                self.send(Update::Permissions(result));
            }
            Command::ListProviders => {
                let providers = self.providers().await;
                self.send(Update::Providers(providers));
            }
            Command::Provider(action) => {
                let result = self.provider_action(action).await;
                let providers = self.providers().await;
                self.send(Update::ProviderResult { result, providers });
            }
            Command::OauthStart(start) => self.login_start(start).await,
            Command::OauthCancel => self.login_cancel().await,
            Command::OauthPaste(url) => self.login_complete(url, None).await,
            Command::RefreshAccountModels {
                provider_id,
                attempt,
            } => {
                self.refresh_account_models(&provider_id, attempt, false)
                    .await;
            }
            Command::LoginStatus(provider_id) => {
                self.read_account(provider_id).await;
            }
            Command::ChatGptProfiles => self.chatgpt_profiles().await,
            Command::SelectChatGptProfile {
                profile_id,
                attempt,
            } => {
                let result = self
                    .client
                    .rpc("account.chatgpt.select", json!({"profileId": profile_id}))
                    .await;
                match result {
                    Ok(_) => {
                        self.chatgpt_profiles().await;
                        self.refresh_account_models(
                            crate::commands::login::CHATGPT_PROVIDER_ID,
                            attempt,
                            true,
                        )
                        .await;
                    }
                    Err(error) => {
                        self.login_event(attempt, OauthEvent::Done(Err(Some(error.to_string()))))
                    }
                }
            }
            Command::LoginUsage(provider_id) => {
                let usage = self.account_usage(&provider_id).await;
                if provider_id == DIM_OAUTH_ID
                    && usage
                        .as_ref()
                        .is_ok_and(|usage| usage.plan_expired == Some(false))
                {
                    self.clear_account_expiration();
                }
                self.send(Update::Usage(usage));
            }
            Command::Logout(target) => {
                let method = format!("{}.logout", target.namespace);
                let result = self
                    .client
                    .rpc(
                        &method,
                        crate::commands::login::target(&target.namespace, &target.provider_id),
                    )
                    .await;
                if target.provider_id == DIM_OAUTH_ID && result.is_ok() {
                    self.clear_account_expiration();
                }
                self.send(Update::Notice(match result {
                    Ok(reply) => {
                        match crate::commands::login::logout_guidance(&target.namespace, &reply) {
                            Some(guidance) => format!("Signed out. {guidance}"),
                            None => "Signed out.".into(),
                        }
                    }
                    Err(error) => format!("Sign-out failed: {error}"),
                }));
                if target.namespace == ACCOUNT_NAMESPACE {
                    self.read_account(target.provider_id).await;
                } else {
                    let providers = self.providers().await;
                    self.send(Update::Providers(providers));
                }
            }
            Command::ShellRun {
                run_id,
                command,
                private,
                ..
            } => {
                if self.shell.is_some() {
                    self.send(Update::ShellDone {
                        run_id,
                        result: Err("A shell command is already running".into()),
                    });
                    return Ok(());
                }
                let branch_id = self.focus.clone();
                let after_seq = self.cursors.get(&branch_id).copied().unwrap_or(0);
                let params = json!({
                    "sessionId": self.session_id,
                    "branchId": branch_id,
                    "runId": run_id,
                    "command": command,
                    "mode": if private { "private" } else { "record" },
                });
                match self.client.send("shell.run", params).await {
                    Ok(id) => {
                        self.shell = Some(ShellState::Request {
                            id,
                            run_id,
                            branch_id,
                            command,
                            private,
                            after_seq,
                            stop_requested: false,
                            recorded_seq: None,
                        });
                    }
                    Err(error) => self.send(Update::ShellDone {
                        run_id,
                        result: Err(error.to_string()),
                    }),
                }
            }
            Command::ShellStop { run_id } => {
                if let Some(shell) = &mut self.shell
                    && shell.run_id() == run_id
                {
                    shell.set_stop_requested(true);
                }
                let params = json!({"sessionId": self.session_id, "runId": run_id});
                match self.client.send("shell.stop", params).await {
                    Ok(id) => self.shell_stops.push(id),
                    Err(error) => self.send(Update::Notice(error.to_string())),
                }
            }
            Command::Mcp(args) => {
                let result = self.mcp(&args).await;
                if let Err(error) = result {
                    self.report(mcp::error(error).to_string(), true);
                }
            }
            Command::Recording(args) => {
                if let Err(error) = self.recording(&args).await {
                    self.report(error.to_string(), true);
                }
            }
            Command::ListPlugins => {
                let plugins = self.plugins().await;
                self.send(Update::Plugins(plugins));
            }
            Command::Plugin(action) => {
                let (method, params) = crate::commands::plugin::call(&action);
                let result = self
                    .client
                    .typed::<PluginReply>(method, params)
                    .await
                    .map_err(|error| error.to_string());
                let plugins = self.plugins().await;
                self.send(Update::PluginResult {
                    action,
                    result,
                    plugins,
                });
            }
            Command::ListRuntimes => {
                let runtimes = self.runtimes().await;
                let plugins = self.plugins().await;
                self.send(Update::Runtimes {
                    result: None,
                    runtimes,
                    plugins,
                });
            }
            Command::Runtime(action) => {
                let result = self.runtime_change(&action).await;
                let runtimes = self.runtimes().await;
                let plugins = self.plugins().await;
                self.send(Update::Runtimes {
                    result: Some(result),
                    runtimes,
                    plugins,
                });
            }
            Command::Management(request) => {
                let cwd = self
                    .session_cwd
                    .as_deref()
                    .unwrap_or(self.options.workspace().as_str());
                let line = (!self.session_id.is_empty()).then(|| {
                    crate::commands::management::SessionLine {
                        session_id: self.session_id.clone(),
                        branch_id: self.focus.clone(),
                    }
                });
                let applied = crate::commands::management::apply(
                    &mut self.client,
                    &request,
                    Some(cwd),
                    line.as_ref(),
                )
                .await;
                self.send(Update::Management(ManagementReply {
                    request,
                    result: applied.result,
                }));
                if let Some(entries) = applied.skills {
                    self.send(Update::Skills(entries));
                }
            }
            Command::SetLocale(language) => crate::commands::management::use_language(language),
            Command::Configure { text, .. } => {
                if self.session_id.is_empty() {
                    if configure::needs_session(&text) {
                        self.report(NO_SESSION.to_owned(), true);
                    } else {
                        self.configure_home(&text).await;
                    }
                    return Ok(());
                }
                let model = self.model.clone();
                let result = configure::run(
                    &mut self.client,
                    &self.session_id,
                    &self.focus,
                    model.as_ref(),
                    &text,
                )
                .await;
                if matches!(text.as_str(), "/effort" | "/reasoning") {
                    self.send(Update::EffortChoices(
                        result
                            .map(|report| report.effort.expect("bare effort query has choices"))
                            .map_err(|error| error.to_string()),
                    ));
                } else {
                    match result {
                        Ok(report) => self.report(report.lines.join("\n"), false),
                        Err(error) => self.report(error.to_string(), true),
                    }
                }
            }
            Command::SelectModel {
                provider_id,
                model_id,
                reasoning_effort,
                label,
            } => {
                if let Err(error) = self
                    .select_model(provider_id, model_id, reasoning_effort, label)
                    .await
                {
                    self.send(Update::Notice(format!("Model switch failed: {error}")));
                }
            }
            Command::AskAnswers {
                session_id,
                call,
                answers,
            } => {
                self.respond_question(session_id, call, Some(answers)).await;
            }
            Command::AskCancel { session_id, call } => {
                self.respond_question(session_id, call, None).await;
            }
            Command::StopQuestion {
                session_id,
                branch_id,
                stop_turn,
            } => {
                let session_line = self.default_branch.as_str();
                let also_session_line = stop_turn && branch_id != session_line;
                for branch in std::iter::once(branch_id.as_str())
                    .chain(also_session_line.then_some(session_line))
                {
                    let result = self.client.rpc("session.stop", json!({"sessionId":session_id,"branchId":branch,"reason":crate::model::view::INTERRUPT_REASON})).await;
                    self.report_failure(result);
                }
            }
            Command::StopTask {
                session_id,
                projection_id,
                target,
            } => {
                if session_id != self.session_id || projection_id != self.projection_id {
                    self.send(Update::Notice(
                        "Task attachment changed; reopen the panel before stopping work".into(),
                    ));
                    return Ok(());
                }
                let params = json!({
                    "sessionId": session_id,
                    "branchId": target.branch_id,
                    "taskId": target.task_id,
                });
                let result = self.client.rpc("session.exec.stop", params).await;
                self.report_failure(result);
            }
            Command::WatchTaskOutput {
                projection_id,
                target,
            } => {
                if projection_id == self.projection_id {
                    self.watch_task_output(target);
                }
            }
            Command::ToolOrigin {
                session_id,
                projection_id,
                branch_id,
                request_id,
                call_id,
                inherited,
            } => {
                if session_id == self.session_id
                    && projection_id == self.projection_id
                    && self.methods.contains("session.tool.get")
                {
                    if inherited {
                        self.enqueue_inherited_tool(&branch_id, &request_id, &call_id);
                    } else {
                        let key = (branch_id.clone(), request_id.clone(), call_id.clone());
                        let queued = self.tool_origins.contains(&key)
                            || self.task_history_request.as_ref().is_some_and(|read| {
                                read.is_tool_origin(&branch_id, &request_id, &call_id)
                            });
                        let needed = self.tool_origin_needed(&branch_id, &request_id, &call_id);
                        if needed && !queued {
                            self.tool_origins.push_back(key);
                        }
                    }
                }
            }
            Command::CompactionDetails {
                projection_id,
                targets,
            } => {
                if projection_id == self.projection_id {
                    self.compaction_targets(targets);
                }
            }
            Command::WatchMember {
                projection_id,
                member,
            } => {
                if projection_id == self.projection_id {
                    self.watch_member(member);
                }
            }
            Command::TaskHistory { projection_id } => {
                if projection_id == self.projection_id {
                    self.retry_task_history();
                    self.discover_workflows();
                }
            }
            Command::WorkflowControl {
                session_id,
                projection_id,
                run_id,
                action,
            } => {
                self.control_workflow(session_id, projection_id, run_id, action)
                    .await;
            }
            Command::StopTasks {
                session_id,
                projection_id,
            } => {
                self.stop_tasks(session_id, projection_id);
            }
            Command::StopMember {
                session_id,
                projection_id,
                member_id,
            } => {
                if session_id != self.session_id || projection_id != self.projection_id {
                    self.send(Update::Notice(
                        "Task attachment changed; reopen the panel before stopping work".into(),
                    ));
                    return Ok(());
                }
                let params = json!({
                    "sessionId": member_id,
                    "reason": "stopped by the user",
                });
                let result = self.client.rpc("session.stop", params).await;
                self.report_failure(result);
            }
            Command::InputControl { input_id, action } => {
                if let Some(notified) = self.retired_inputs.get_mut(&input_id) {
                    if !std::mem::replace(notified, true) {
                        self.send(Update::Notice(QUEUE_LEFT.into()));
                    }
                    return Ok(());
                }
                let Some((sequence, user)) = self.shown().held_input(&input_id) else {
                    return Ok(());
                };
                let mut params = json!({
                    "sessionId": self.session_id,
                    "branchId": self.focus,
                    "inputId": input_id,
                });
                if action == "steer" {
                    if self.methods.contains("session.sources") {
                        params["steerSequence"] = json!(sequence);
                    } else {
                        params["steer"] = json!(user);
                    }
                }
                let recalled = (action == "withdraw").then(|| user.clone());
                #[derive(Deserialize)]
                struct Withdrawn {
                    status: String,
                    #[serde(default)]
                    warnings: Vec<dim_agent_types::SubmitWarning>,
                }
                let result = self
                    .client
                    .typed::<Withdrawn>("session.input.withdraw", params)
                    .await;
                if let Ok(withdrawn) = &result {
                    self.report_warnings(&withdrawn.warnings);
                    self.retired_inputs
                        .insert(input_id, withdrawn.status == "notHeld");
                }
                match (result, recalled) {
                    (Ok(withdrawn), _) if withdrawn.status == "notHeld" => {
                        self.send(Update::Notice(QUEUE_LEFT.into()))
                    }
                    (Ok(withdrawn), Some(user)) if withdrawn.status == "deleted" => {
                        self.send(Update::Withdrawn(user));
                    }
                    (Ok(_), _) => {}
                    (Err(error), _) => self.send(Update::Notice(error.to_string())),
                }
            }
        }
        Ok(())
    }

    pub(super) async fn account_usage(&mut self, provider_id: &str) -> Result<Usage, String> {
        self.client
            .typed("account.usage", json!({"providerId": provider_id}))
            .await
            .map_err(
                |error| match error.downcast_ref::<client::RpcError>().and_then(app_error) {
                    Some("unknown_method") => USAGE_MISSING.to_owned(),
                    _ => error.to_string(),
                },
            )
    }

    pub(super) async fn request_context(&mut self, report: bool, line: &str) {
        if let Some((_, requested_report)) = &mut self.context_request {
            *requested_report |= report;
            return;
        }
        self.context_stale = false;
        match self
            .client
            .send(
                "session.context.usage",
                json!({"sessionId": self.session_id, "branchId": line}),
            )
            .await
        {
            Ok(request) => self.context_request = Some((request, report)),
            Err(error) => {
                self.send(Update::Context(None));
                if report {
                    self.report(error.to_string(), true);
                }
            }
        }
    }

    pub(super) async fn poll_context(&mut self) {
        if self.context_stale && !self.session_id.is_empty() && self.context_request.is_none() {
            let line = self.default_branch.clone();
            self.request_context(false, &line).await;
        }
    }

    pub(super) async fn compact(&mut self, line: &str, focus: Option<&str>) {
        let params = serde_json::to_value(dim_client::wire::CompactParams {
            session_id: &self.session_id,
            branch_id: line,
            focus,
        })
        .expect("compact request");
        match self.client.send("session.context.compact", params).await {
            Ok(request) => self.compact_requests.push(request),
            Err(error) => self.send(Update::Compacted(CompactReply::Failed(error.to_string()))),
        }
    }

    pub(super) fn title_notice(&mut self, data: &serde_json::Value) {
        let Some(revision) = data["titleRevision"].as_u64() else {
            return;
        };
        if revision <= self.title_revision {
            return;
        }
        self.title_revision = revision;
        self.session_title = stored_title(data["title"].as_str()).map(str::to_owned);
        self.publish();
    }

    pub(super) async fn rename(&mut self, title: Option<String>) {
        let reply = crate::commands::session::set_title(
            &mut self.client,
            &self.session_id,
            title.as_deref(),
        )
        .await;
        self.send(Update::Renamed(reply));
    }

    pub(super) async fn home(&mut self) {
        if self.session_id.is_empty() {
            return;
        }
        self.parked = self.invalidate_projection();
        self.send(Update::Permissions(Ok(dim_agent_types::PermissionPolicy {
            preset: self
                .options
                .permission
                .unwrap_or(dim_agent_types::PermissionPreset::WorkspaceWrite),
            ..Default::default()
        })));
        self.send(Update::Context(None));
        self.startup_pending = true;
        self.send(Update::Switched {
            session_id: String::new(),
            kind: SwitchKind::New,
            cwd: None,
        });
        self.read_skills().await;
    }

    pub(super) async fn delete_session(&mut self, session_id: &str) -> DeleteOutcome {
        if !self.client.supports(&["session.delete"]) {
            return DeleteOutcome::Unsupported;
        }
        match self
            .client
            .typed::<crate::commands::session::Deleted>(
                "session.delete",
                json!({"sessionId": session_id}),
            )
            .await
        {
            Ok(reply) if reply.deleted == Some(false) => DeleteOutcome::NothingRemoved,
            Ok(_) => DeleteOutcome::Deleted,
            Err(error) => {
                let removal_failed = error
                    .downcast_ref::<client::RpcError>()
                    .is_some_and(|rpc| rpc.code == -32603);
                let reason = crate::commands::session::reason(&error);
                if removal_failed {
                    DeleteOutcome::ClosedNotRemoved(reason)
                } else {
                    DeleteOutcome::Failed(reason)
                }
            }
        }
    }

    pub(super) async fn goal(&mut self, request: crate::model::goal::Request) {
        if self.session_id.is_empty() {
            self.report(format!("Goal: {NO_SESSION}"), true);
            return;
        }
        if !crate::model::goal::available(&mut self.client, &self.session_id).await {
            self.report(crate::model::goal::NOT_AVAILABLE.into(), true);
            return;
        }
        let branch = self.focus.clone();
        let result = async {
            let params = json!({"sessionId": self.session_id, "branchId": branch});
            let mut state: dim_agent_types::GoalRead = self
                .client
                .typed("session.goal.get", params.clone())
                .await?;
            let call = crate::model::goal::call(&request, state.goal.as_ref());
            if let Some(call) = call {
                let mut write = params.clone();
                if let Some(objective) = crate::model::goal::objective(&request) {
                    write["objective"] = json!(objective);
                }
                match self.client.rpc(call.method(), write).await {
                    Ok(_) => {
                        state = self.client.typed("session.goal.get", params).await?;
                    }
                    Err(error)
                        if call == crate::model::goal::Call::Resume
                            && crate::client::app_error(&error) == Some("no_goal") =>
                    {
                        state.goal = None;
                    }
                    Err(error) => return Err(error),
                }
            }
            let report = crate::model::goal::report(&branch, call, state.goal.as_ref()).join("\n");
            if let Some(projection) = transcript_mut(&mut self.projection, &mut self.lines, &branch)
            {
                projection.goal = state.goal;
            }
            self.changed();
            Ok::<_, crate::Error>(report)
        }
        .await;
        match result {
            Ok(report) => self.report(report, false),
            Err(error) => self.report(format!("Goal: {error}"), true),
        }
    }

    pub(super) fn reset_loops(&mut self) {
        self.loop_request = None;
        self.active_loops = LoopCount::Hidden;
        self.loop_stale = !self.session_id.is_empty() && self.methods.contains("session.loop.list");
    }

    pub(super) async fn poll_loops(&mut self) {
        if self.loop_stale && self.loop_request.is_none() {
            self.loop_stale = false;
            self.loop_request = self
                .client
                .send(
                    "session.loop.list",
                    crate::model::loop_view::list_request(&self.session_id, &self.focus),
                )
                .await
                .ok();
            if self.loop_request.is_none() && self.active_loops != LoopCount::Unavailable {
                self.active_loops = LoopCount::Unavailable;
                self.changed();
            }
        }
    }

    pub(super) async fn loop_command(&mut self, request: crate::model::loop_view::Request) {
        if self.session_id.is_empty() {
            self.report(format!("Loop: {NO_SESSION}"), true);
            return;
        }
        if !crate::model::loop_view::available(&mut self.client, &self.session_id).await {
            self.report(crate::model::loop_view::NOT_AVAILABLE.into(), true);
            return;
        }
        let branch = self.focus.clone();
        let result = async {
            match request {
                crate::model::loop_view::Request::Show => {
                    let loops =
                        crate::model::loop_view::list(&mut self.client, &self.session_id, &branch)
                            .await?;
                    Ok::<_, crate::Error>(
                        crate::model::loop_view::report(&branch, &loops).join("\n"),
                    )
                }
                crate::model::loop_view::Request::Start {
                    prompt,
                    every_seconds,
                } => {
                    let created = self
                        .client
                        .rpc(
                            "session.loop.start",
                            crate::model::loop_view::start_request(
                                &self.session_id,
                                &branch,
                                &prompt,
                                every_seconds,
                            ),
                        )
                        .await?;
                    let id = created["loop"]["loopId"].as_str().unwrap_or_default();
                    Ok(format!(
                        "Loop {id} started on {branch} ({}).",
                        crate::model::loop_view::cadence_text(every_seconds)
                    ))
                }
                crate::model::loop_view::Request::Stop(loop_id) => {
                    let loop_id = match loop_id {
                        Some(id) => id,
                        None => match crate::model::loop_view::only_live(
                            &mut self.client,
                            &self.session_id,
                            &branch,
                        )
                        .await?
                        {
                            Some(id) => id,
                            None => {
                                return Ok(format!(
                                    "No single live loop on {branch}; name one with /loop stop ID."
                                ));
                            }
                        },
                    };
                    self.client
                        .rpc(
                            "session.loop.stop",
                            json!({"sessionId": self.session_id, "loopId": loop_id}),
                        )
                        .await?;
                    Ok(format!("Loop {loop_id} stopped."))
                }
            }
        }
        .await;
        match result {
            Ok(report) => self.report(report, false),
            Err(error) => self.report(format!("Loop: {error}"), true),
        }
    }
}
