use super::*;

impl Worker {
    pub(super) fn attached(&self, session_id: &str, projection_id: u64) -> bool {
        !self.session_id.is_empty()
            && session_id == self.session_id
            && projection_id == self.projection_id
    }

    pub(super) fn report_failure<T>(&self, result: crate::Result<T>) -> bool {
        match result {
            Ok(_) => true,
            Err(error) => {
                self.send(Update::Notice(error.to_string()));
                false
            }
        }
    }

    pub(super) async fn register_ui(&mut self) -> crate::Result<()> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Attached {
            ui_id: String,
        }
        if self.ui_identity.is_none() && self.client.offers("ui.leaf.2") {
            if let Some(node) = self.leaf_node.take() {
                let _ = node.dispose().await;
            }
            self.leaf_closed = None;
            let leaf = crate::commands::leaf::Leaf::bind(&self.options)?;
            #[derive(serde::Serialize)]
            #[serde(rename_all = "camelCase")]
            struct OpenLeaf<'a> {
                session_id: &'a str,
                kind: &'static str,
                peer: &'a str,
                address: String,
            }
            let params = serde_json::to_value(OpenLeaf {
                session_id: &self.session_id,
                kind: "tui",
                peer: &leaf.peer,
                address: crate::commands::sharing::leaf_address(
                    self.options.endpoint.as_deref(),
                    &leaf.address,
                )
                .await?,
            })?;
            let (end, closed) = tokio::sync::oneshot::channel();
            let node = self.ctx.plugin(leaf.node(end));
            (&node).await.map_err(crate::plugin_error)?;
            match self.client.typed("ui.open", params).await {
                Ok(opened) => {
                    self.ui_identity = Some(opened);
                    self.leaf_node = Some(node);
                    self.leaf_closed = Some(closed);
                }
                Err(error) => {
                    node.dispose().await?;
                    return Err(error);
                }
            }
        }
        if !self.client.offers("ui.attach") {
            return Ok(());
        }
        let mut params = json!({"sessionId": self.session_id, "kind": "tui"});
        if let Some(identity) = &self.ui_identity {
            params["uiId"] = json!(identity.ui_id);
            params["token"] = json!(identity.token);
        }
        match self.client.typed::<Attached>("ui.attach", params).await {
            Ok(attached) => self.ui_id = Some(attached.ui_id),
            Err(error) => self.send(Update::Notice(format!(
                "Interface registration failed: {error}"
            ))),
        }
        Ok(())
    }

    pub(super) fn web_url(&self, url: &str) -> String {
        if self.session_id.is_empty() {
            return url.to_owned();
        }
        let (base, fragment) = url.split_once('#').unwrap_or((url, ""));
        let mut scoped = format!("{}/chat/{}", base.trim_end_matches('/'), self.session_id);
        if !fragment.is_empty() {
            scoped.push('#');
            scoped.push_str(fragment);
        }
        scoped
    }

    pub(super) async fn message(&mut self, message: Message) -> crate::Result<()> {
        let (method, params) = match message {
            Message::Notice { method, params } => (method, params),
            Message::Response { id, result } => {
                if let Some(panel) = self.report_generations.remove(&id) {
                    let reply = result
                        .map_err(Into::into)
                        .and_then(|value| serde_json::from_value(value).map_err(Into::into))
                        .map(crate::projection::report::Reply::Generated);
                    self.report_reply(panel, reply);
                    return Ok(());
                }
                if let Some(read) = self.approval_details.remove(&id) {
                    self.member_approval_reply(read, result).await?;
                    return Ok(());
                }
                if self.directory_request == Some(id) {
                    self.directory_reply(result);
                    return Ok(());
                }
                if self
                    .inherited
                    .as_ref()
                    .and_then(|inherited| inherited.tool_request.as_ref())
                    .is_some_and(|tool| tool.id == id)
                {
                    self.inherited_tool_reply(result);
                    return Ok(());
                }
                if self
                    .inherited
                    .as_ref()
                    .and_then(|inherited| inherited.request.as_ref())
                    .is_some_and(|request| request.id == id)
                {
                    return self.inherited_reply(result);
                }
                self.reply(id, result).await?;
                return Ok(());
            }
        };
        match method.as_str() {
            "management.progress"
                if params["method"] == "shell.run"
                    && matches!(
                        &self.shell,
                        Some(ShellState::Request { id, .. }) if params["id"].as_u64() == Some(*id)
                    ) =>
            {
                let run_id = self.shell.as_ref().expect("shell run").run_id().to_owned();
                let data = &params["data"];
                if let Some(text) = data["text"].as_str() {
                    self.send(Update::ShellProgress {
                        run_id,
                        text: text.to_owned(),
                        skipped: data["skipped"].as_u64().unwrap_or(0),
                    });
                }
            }
            "session.event" | "session.display" => {
                let notice: EventNotice = if method == "session.display" {
                    serde_json::from_value::<DisplayNotice>(params)?.into()
                } else {
                    serde_json::from_value(params)?
                };
                if notice.session_id == self.session_id {
                    if notice.branch_id == self.default_branch
                        && matches!(notice.event.content, EventContent::ModelEnd(_))
                    {
                        self.context_stale = true;
                    }
                    match &notice.event.content {
                        EventContent::TurnStart(_) => {
                            self.shutdown_interrupted = false;
                        }
                        EventContent::TurnEnd(data) => match &data.outcome {
                            dim_agent_types::TurnOutcome::Cancelled { reason }
                                if reason == "timeline closed" =>
                            {
                                self.shutdown_interrupted = true;
                            }
                            dim_agent_types::TurnOutcome::Completed { .. } => {
                                self.shutdown_interrupted = false;
                            }
                            _ => {}
                        },
                        _ => {}
                    }
                    let completed = match &notice.event.content {
                        EventContent::TurnEnd(data)
                            if notice.branch_id == self.default_branch
                                && matches!(
                                    data.outcome,
                                    dim_agent_types::TurnOutcome::Completed { .. }
                                ) =>
                        {
                            Some(data.turn_id.clone())
                        }
                        _ => None,
                    };
                    self.task_event(&notice.branch_id, notice.event);
                    if let Some(turn_id) = completed {
                        self.publish();
                        self.send(Update::TurnCompleted { turn_id });
                    }
                } else if notice.branch_id == DEFAULT_BRANCH_ID
                    && self.observes_member(&notice.session_id)
                {
                    self.member_notice(&notice.session_id, member::Notice::Event(notice.event));
                }
            }
            "session.model.progress" => {
                let notice: Progress = serde_json::from_value(params)?;
                if notice.session_id == self.session_id {
                    if let Some(transcript) =
                        transcript_mut(&mut self.projection, &mut self.lines, &notice.branch_id)
                    {
                        transcript.progress(&notice);
                    }
                    self.changed();
                } else if notice.branch_id == DEFAULT_BRANCH_ID
                    && self.observes_member(&notice.session_id)
                {
                    let session_id = notice.session_id.clone();
                    self.member_notice(&session_id, member::Notice::Progress(notice));
                }
            }
            "session.state" => {
                let notice: StateNotice = serde_json::from_value(params)?;
                if notice.session_id == self.session_id {
                    self.discover_branch(&notice.branch_id);
                    self.task_history
                        .get_mut(&notice.branch_id)
                        .expect("discovered branch")
                        .running = Some(notice.running);
                    if let Some(transcript) =
                        transcript_mut(&mut self.projection, &mut self.lines, &notice.branch_id)
                    {
                        transcript.set_running(notice.running);
                    }
                    self.context_stale |=
                        notice.branch_id == self.default_branch && !notice.running;
                    self.changed();
                } else if notice.branch_id == DEFAULT_BRANCH_ID
                    && self.observes_member(&notice.session_id)
                {
                    self.member_notice(&notice.session_id, member::Notice::State(notice.running));
                }
            }
            "approval.request" => {
                let notice: ApprovalNotice = serde_json::from_value(params)?;
                if notice.session_id == self.session_id {
                    let always = self
                        .client
                        .supports(&permission::RULE_METHODS)
                        .then(|| permission::always_command(&notice.call).map(str::to_owned))
                        .flatten();
                    let member = notice.call.name == dim_agent_types::MEMBER_APPROVAL_ALLOW;
                    let branch_id = notice.branch_id.clone();
                    let request_id = notice.request_id.clone();
                    self.projection
                        .add_approval(crate::model::view::ApprovalView {
                            member: None,
                            request_id: notice.request_id,
                            branch_id: notice.branch_id,
                            reason: notice.reason,
                            tool_name: notice.call.name,
                            tool_input: Value::Object(notice.call.input),
                            always,
                            env: notice.env,
                            grant: notice.grant,
                        });
                    self.changed();
                    if member {
                        self.publish();
                        self.read_member_approval(&branch_id, &request_id, false)
                            .await?;
                    }
                }
            }
            "approval.resolved" | "approval.cancelled" => {
                let notice: CancelNotice = serde_json::from_value(params)?;
                if notice.session_id == self.session_id
                    && self.projection.approvals().iter().any(|approval| {
                        approval.request_id == notice.request_id
                            && approval.branch_id == notice.branch_id
                    })
                {
                    self.projection
                        .remove_approval(&notice.branch_id, &notice.request_id);
                    self.changed();
                }
            }
            "session.notice"
                if params["sessionId"] == self.session_id
                    && params["source"] == "workflow"
                    && params["kind"] == "event" =>
            {
                self.workflow_notice(&params["data"]);
            }
            "session.notice"
                if params["sessionId"] == self.session_id
                    && params["source"] == "Scheduler"
                    && params["kind"] == "loop"
                    && params["data"]["branchId"] == self.focus =>
            {
                self.loop_stale = true;
            }
            "session.notice"
                if params["sessionId"] == self.session_id
                    && params["source"] == "SessionStore"
                    && params["kind"] == "title" =>
            {
                self.title_notice(&params["data"]);
            }
            "session.notice"
                if params["sessionId"] == self.session_id
                    && params["source"] == "SessionEnvironments"
                    && params["kind"] == "environments" =>
            {
                if let Some(envs) = parse_session_envs(&params["data"]) {
                    self.send(Update::SessionEnvironments(Some(envs)));
                }
            }
            "session.notice"
                if params["sessionId"] == self.session_id
                    && params["source"]
                        == dim_agent_capabilities::agent_loop::prompt_suggestion::NOTICE_SOURCE =>
            {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct Suggestion {
                    turn_id: String,
                    #[serde(default)]
                    text: Option<String>,
                }
                let notice: Suggestion = serde_json::from_value(params["data"].clone())?;
                match notice.text {
                    Some(text) if params["kind"] == "offer" => {
                        self.send(Update::SuggestionOffer {
                            turn_id: notice.turn_id,
                            text,
                        });
                    }
                    _ => self.send(Update::SuggestionCleared {
                        turn_id: notice.turn_id,
                    }),
                }
            }
            "session.notice"
                if params["sessionId"] == self.session_id
                    && params["source"] == "Collaboration"
                    && params["kind"] == "memberApprovalEnded" =>
            {
                let ended: dim_agent_types::MemberApprovalEnded =
                    serde_json::from_value(params["data"].clone())?;
                let requests: Vec<_> = self
                    .projection
                    .approvals()
                    .into_iter()
                    .filter(|approval| {
                        approval.branch_id == ended.branch_id
                            && approval.tool_name == dim_agent_types::MEMBER_APPROVAL_ALLOW
                            && approval.tool_input["approvalId"] == ended.approval_id
                    })
                    .collect();
                for approval in requests {
                    self.projection
                        .remove_approval(&approval.branch_id, &approval.request_id);
                    let _ = self.client.rpc("approval.respond", json!({"sessionId":self.session_id,"branchId":ended.branch_id,"requestId":approval.request_id,"decision":"deny"})).await;
                }
                self.changed();
            }
            "session.mcp.state" => {
                let state: mcp::State = serde_json::from_value(params)?;
                if state.session_id == self.session_id {
                    let required: std::collections::HashSet<_> = state
                        .servers
                        .into_iter()
                        .filter(|server| server.state == "auth_required")
                        .map(|server| server.id)
                        .collect();
                    for id in required.difference(&self.mcp_required) {
                        self.send(Update::Notice(format!(
                            "MCP {id:?}: sign-in required. Run /mcp login {id:?}."
                        )));
                    }
                    self.mcp_required = required;
                }
            }
            "session.lagged" => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct Lagged {
                    session_id: String,
                }
                let notice: Lagged = serde_json::from_value(params)?;
                if notice.session_id == self.session_id {
                    self.resync_session().await?;
                } else if self.observes_member(&notice.session_id) {
                    self.resync_member(&notice.session_id);
                }
            }
            "session.closed" => {
                let notice: ClosedNotice = serde_json::from_value(params)?;
                if self.observes_member(&notice.session_id) {
                    self.member_closed(&notice.session_id);
                } else if notice.session_id == self.session_id {
                    return Err("Session closed while attached".into());
                }
            }
            "ui.shutdown" => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct Shutdown {
                    ui_id: String,
                    reason: String,
                }
                let notice: Shutdown = serde_json::from_value(params)?;
                if self.ui_id.as_deref() == Some(notice.ui_id.as_str()) {
                    self.send(Update::Shutdown {
                        reason: notice.reason,
                    });
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) async fn read_member_approval(
        &mut self,
        branch_id: &str,
        request_id: &str,
        allow: bool,
    ) -> crate::Result<()> {
        if let Some(read) = self.approval_details.values_mut().find(|read| {
            read.projection_id == self.projection_id
                && read.branch_id == branch_id
                && read.request_id == request_id
        }) {
            read.allow |= allow;
            return Ok(());
        }
        let id = self
            .client
            .send(
                dim_agent_types::MEMBER_APPROVAL_GET,
                json!({"sessionId":self.session_id,"branchId":branch_id,"requestId":request_id}),
            )
            .await?;
        self.approval_details.insert(
            id,
            MemberDetailRead {
                projection_id: self.projection_id,
                branch_id: branch_id.into(),
                request_id: request_id.into(),
                allow,
            },
        );
        self.projection.member_approval(branch_id, request_id, None);
        self.changed();
        Ok(())
    }

    pub(super) async fn member_approval_reply(
        &mut self,
        read: MemberDetailRead,
        result: std::result::Result<serde_json::Value, client::RpcError>,
    ) -> crate::Result<()> {
        if read.projection_id != self.projection_id
            || !self.projection.approvals().iter().any(|approval| {
                approval.branch_id == read.branch_id
                    && approval.request_id == read.request_id
                    && approval.tool_name == dim_agent_types::MEMBER_APPROVAL_ALLOW
            })
        {
            return Ok(());
        }
        let detail = result
            .map_err(crate::model::member_approval::DetailError::from)
            .and_then(|value| {
                serde_json::from_value::<dim_agent_types::MemberApprovalDetail>(value).map_err(
                    |error| {
                        crate::model::member_approval::DetailError::Failed(format!(
                            "Invalid member approval detail: {error}"
                        ))
                    },
                )
            });
        match detail {
            Ok(dim_agent_types::MemberApprovalDetail::Pending { descriptor, .. }) => {
                self.projection.member_approval(
                    &read.branch_id,
                    &read.request_id,
                    Some(Ok(*descriptor)),
                );
                if read.allow {
                    let result = self.client.rpc("approval.respond", json!({"sessionId":self.session_id,"branchId":read.branch_id,"requestId":read.request_id,"decision":"allow"})).await;
                    if self.report_failure(result) {
                        self.projection
                            .remove_approval(&read.branch_id, &read.request_id);
                    } else {
                        self.send(Update::ApprovalPending {
                            branch_id: read.branch_id,
                            request_id: read.request_id,
                        });
                    }
                }
            }
            Ok(dim_agent_types::MemberApprovalDetail::Ended) => {
                self.projection
                    .remove_approval(&read.branch_id, &read.request_id);
                let _ = self.client.rpc("approval.respond", json!({"sessionId":self.session_id,"branchId":read.branch_id,"requestId":read.request_id,"decision":"deny"})).await;
                self.send(Update::Notice("Member request ended".into()));
            }
            Err(error) => {
                self.projection.member_approval(
                    &read.branch_id,
                    &read.request_id,
                    Some(Err(error)),
                );
                self.send(Update::ApprovalPending {
                    branch_id: read.branch_id,
                    request_id: read.request_id,
                });
            }
        }
        self.changed();
        Ok(())
    }

    pub(super) fn report(&self, text: String, warning: bool) {
        self.send(Update::Report { text, warning });
    }
}
