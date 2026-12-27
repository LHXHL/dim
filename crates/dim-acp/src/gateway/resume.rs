use super::*;
use dim_client::wire::BranchDirectory;
use prompts::SessionId;
use std::time::Duration;
use v2::SessionUpdate as Update;

pub(super) struct Pending {
    pub(super) token: u64,
    reply: Responder,
    staged: crate::mcp::Bindings,
    stop: CancellationToken,
    held: Vec<(String, Value)>,
    bytes: usize,
}

impl Pending {
    pub(super) fn abort(self, error: Error) -> Result<(), Error> {
        self.stop.cancel();
        self.reply.respond_with_error(error)
    }

    pub(super) fn hold(&mut self, method: &str, params: &Value) -> Result<bool, Error> {
        let size = |value: &Value| {
            serde_json::to_vec(value)
                .map(|v| v.len())
                .map_err(|_| Error::internal_error())
        };
        let mut bytes = self.bytes + size(params)?;
        let replace = method == "session.model.progress"
            && self.held.last().is_some_and(|(last, prev)| {
                last == method
                    && ["branchId", "requestId", "textOffset"]
                        .iter()
                        .all(|key| prev[*key] == params[*key])
            });
        if replace {
            bytes -= size(&self.held.last().unwrap().1)?;
        }
        if bytes > 8 * 1024 * 1024 || (!replace && self.held.len() >= 4096) {
            return Ok(false);
        }
        if replace {
            self.held.pop();
        }
        self.held.push((method.into(), params.clone()));
        self.bytes = bytes;
        Ok(true)
    }
}

pub(crate) struct Ready {
    session: Box<Session>,
    updates: Vec<Update>,
    attached: Attached,
}

async fn step<T>(future: impl Future<Output = Result<T, Error>>) -> Result<T, Error> {
    tokio::time::timeout(Duration::from_secs(30), future)
        .await
        .map_err(|_| Error::new(-32001, "Session resume timed out"))?
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Read<'a> {
    session_id: &'a str,
    branch_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    through: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    after: Option<Value>,
}

impl Read<'_> {
    async fn pending(&mut self, rpc: &Rpc, s: &mut Session) -> Result<Vec<Update>, Error> {
        let mut tasks = Vec::new();
        let mut inputs = Vec::new();
        for method in [
            "session.exec.pending",
            "session.input.pending",
            "session.question.pending",
        ] {
            if !s.config.methods.contains(method) {
                continue;
            }
            loop {
                let value = step(rpc.call(method, encode_native(&*self)?)).await?;
                let (branch, through, next) = match method {
                    "session.exec.pending" => {
                        let page: PendingTasks = decode_native(value)?;
                        tasks.extend(page.tasks);
                        (page.branch_id, page.through, page.next)
                    }
                    "session.input.pending" => {
                        let page: PendingInputs = decode_native(value)?;
                        inputs.extend(page.inputs);
                        (page.branch_id, page.through, page.next)
                    }
                    _ => {
                        let page: PendingQuestions = decode_native(value)?;
                        s.question_through
                            .insert(page.branch_id.clone(), page.through);
                        for batch in page.batches {
                            let calls: Vec<_> = batch
                                .calls
                                .into_iter()
                                .map(|call| ToolCallView {
                                    id: call.id,
                                    name: call.name,
                                    input: call.input,
                                    mcp: None,
                                })
                                .collect();
                            s.questions.asked(
                                &page.branch_id,
                                &batch.event_id,
                                &batch.request_id,
                                &calls,
                            );
                        }
                        (page.branch_id, page.through, page.next)
                    }
                };
                if branch != self.branch_id
                    || Some(through) != self.through
                    || next.is_some() && next == self.after
                {
                    return Err(Error::internal_error());
                }
                self.after = next;
                if self.after.is_none() {
                    break;
                }
            }
        }
        let updates = s.sync_v2(&tasks, &inputs, s.projection.turn.clone(), false);
        for input in inputs {
            s.projection.pending_input(input);
        }
        Ok(updates
            .into_iter()
            .filter(|u| !matches!(u, Update::StateUpdate(_)))
            .collect())
    }

    async fn current(&mut self, rpc: &Rpc, s: &mut Session) -> Result<(), Error> {
        let state: TurnRead = step(rpc.typed("session.turn.get", encode_native(&*self)?)).await?;
        if state.branch_id != self.branch_id {
            return Err(Error::internal_error());
        }
        self.through = Some(state.through);
        s.projection.through = state.through;
        let mut after = state.turn.as_ref().map_or(0, |turn| turn.sequence);
        s.projection.turn = state
            .turn
            .filter(|turn| !turn.ended)
            .map(|turn| turn.turn_id);
        while after < state.through {
            let (page, next) = step(prompts::forward(
                rpc,
                self.session_id,
                self.branch_id,
                after,
                self.through,
            ))
            .await?;
            for raw in page.events {
                let event: Event = decode_native(raw)?;
                if matches!(
                    &event.content,
                    EventContent::CompactionStart(_)
                        | EventContent::Compaction(_)
                        | EventContent::CompactionSummary(_)
                        | EventContent::ModelStart(_)
                        | EventContent::ModelEnd(_)
                ) {
                    s.project_v2(&event);
                }
            }
            let Some(cursor) = next else { break };
            after = cursor;
        }
        if let Some(active) = state.output {
            s.projection.active_output(&active);
        }
        Ok(())
    }
}

async fn directory(rpc: &Rpc, id: &str) -> Result<BranchDirectory, Error> {
    step(rpc.typed(
        "session.branches",
        encode_native(SessionId { session_id: id })?,
    ))
    .await
}

async fn prepare(rpc: &Rpc, id: &str, args: v2::ResumeSessionRequest) -> Result<Box<Ready>, Error> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Attach<'a> {
        session_id: &'a str,
        expected_cwd: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        display: Option<bool>,
    }
    let cwd = canonical(&args.cwd.into_inner()).await?;
    let attached: Attached = step(
        rpc.typed(
            "session.attach",
            encode_native(Attach {
                session_id: id,
                expected_cwd: &cwd,
                display: (rpc.supports("session.history.display")
                    && rpc.supports("session.history.detail"))
                .then_some(true),
            })?,
        ),
    )
    .await?;
    let tree = directory(rpc, id).await?;
    let branch = tree
        .default_branch_id
        .as_deref()
        .or_else(|| {
            attached
                .default_branch
                .as_ref()
                .map(|b| b.branch_id.as_str())
        })
        .unwrap_or(ROOT_BRANCH_ID);
    let model = if branch == ROOT_BRANCH_ID {
        attached.configuration()
    } else if rpc.supports("session.model.get") {
        step(crate::config::adopted(rpc, id, branch, None)).await?.1
    } else {
        None
    };
    let mut config = step(Config::read(rpc, id, branch, model)).await?;
    for option in args.config_options {
        if let Some(value) = option.value.as_id() {
            match step(
                config
                    .clone()
                    .set(rpc, id, branch, &option.config_id.0, &value.0, true),
            )
            .await
            {
                Ok(updated) => config = updated.config,
                Err(error)
                    if error.code == agent_client_protocol::ErrorCode::INVALID_PARAMS
                        && error.data.is_none() => {}
                Err(error) => return Err(error),
            }
        }
    }
    let mut session = Box::new(Session {
        v2: prompts::State::new(true),
        goal: goal::State::default(),
        grantable: attached.origin.as_deref().is_some_and(|o| o != "internal")
            && attached.parent_session_id.is_none(),
        projection: Projection::new(branch, cwd.clone(), false),
        cwd,
        config,
        agent_id: attached.agent_id.clone(),
        prompt: None,
        command: None,
        configuring: false,
        policy_revision: 0,
        model_through: 0,
        questions: Default::default(),
        question_through: HashMap::new(),
        usage_pending: false,
        title_revision: None,
        subagents: Default::default(),
        stopping: false,
        removing: false,
        approvals: TaskTracker::new(),
        pending_remove: None,
        recovery: None,
        chain: None,
        before: None,
    });
    let mut read = Read {
        session_id: id,
        branch_id: branch,
        through: None,
        after: None,
    };
    read.current(rpc, &mut session).await?;
    if rpc.supports("session.model.get") {
        let (cut, model) = step(crate::config::adopted(rpc, id, branch, read.through)).await?;
        session.model_through = cut;
        if model.is_some() {
            session.config.model = model;
        }
    }
    let updates = read.pending(rpc, &mut session).await?;
    if directory(rpc, id)
        .await?
        .default_branch_id
        .as_deref()
        .is_some_and(|b| b != branch)
    {
        return Err(busy());
    }
    Ok(Box::new(Ready {
        session,
        updates,
        attached,
    }))
}

impl Gateway {
    pub(super) fn resume_v2(
        &mut self,
        mut args: v2::ResumeSessionRequest,
        reply: Responder,
    ) -> Result<(), Error> {
        let id = args.session_id.to_string();
        let mut ids = HashSet::new();
        if args.replay_from.is_some()
            || args.system_prompt.is_some()
            || !args.config_options.is_empty() && !self.options_supported()
            || args.config_options.iter().any(|item| {
                !ids.insert(&item.config_id)
                    || matches!(item.value, v2::SessionConfigOptionValue::Other(_))
            })
            || !args.mcp_servers.is_empty() && !self.mcp.supported()
            || !args.cwd.0.is_absolute()
            || !args.additional_directories.is_empty()
        {
            return reply.respond_with_error(Error::invalid_params());
        }
        if self.resumes.contains_key(&id) {
            return reply.respond_with_error(Error::invalid_request());
        }
        if self.closing.contains_key(&id)
            || matches!(self.sessions.get(&id), Some(Slot::Loading(_)))
            || !self.sessions.contains_key(&id)
                && self.sessions.len() + self.resumes.len() + self.creating >= 128
        {
            return reply.respond_with_error(busy());
        }
        let servers = match crate::mcp::v2_servers(
            std::mem::take(&mut args.mcp_servers),
            self.rpc.supports("mcp.temporary.stdio"),
        ) {
            Ok(servers) => servers,
            Err(e) => return reply.respond_with_error(e),
        };
        let staged = match self.mcp.stage(&id, servers) {
            Ok(mcp) => mcp,
            Err(error) => return reply.respond_with_error(error),
        };
        self.next_preparation += 1;
        let token = self.next_preparation;
        let cancel = reply.cancellation();
        let stop = CancellationToken::new();
        self.resumes.insert(
            id.clone(),
            Pending {
                token,
                reply,
                staged: staged.clone(),
                stop: stop.clone(),
                held: Vec::new(),
                bytes: 0,
            },
        );
        let rpc = self.rpc.clone();
        self.spawn(async move {
            let result = tokio::select! {
                biased;
                _=stop.cancelled()=>Err(rpc::unavailable()),
                _=cancel.cancelled()=>Err(Error::request_cancelled()),
                result=async {
                    let ready=prepare(&rpc,&id,args).await?;
                    step(staged.ensure(&id)).await?;
                    Ok(ready)
                }=>result,
            };
            Work::Resumed(id, token, result)
        });
        Ok(())
    }

    pub(super) fn abort_resumes(&mut self) -> Result<(), Error> {
        for (_, pending) in self.resumes.drain() {
            pending.abort(rpc::unavailable())?;
        }
        Ok(())
    }

    pub(super) async fn finish_resume(
        &mut self,
        id: String,
        token: u64,
        result: Result<Box<Ready>, Error>,
    ) -> Result<(), Error> {
        if self
            .resumes
            .get(&id)
            .is_none_or(|pending| pending.token != token)
        {
            return Ok(());
        }
        let pending = self.resumes.remove(&id).unwrap();
        pending.stop.cancel();
        let result = if pending.reply.cancellation().is_cancelled() {
            Err(Error::request_cancelled())
        } else {
            result
        };
        let ready = match result {
            Err(error) => {
                let closed = error
                    .data
                    .as_ref()
                    .is_some_and(|d| d["nativeAppError"] == "session_closed");
                if closed {
                    if let Some(Slot::Ready(mut s)) = self.sessions.remove(&id) {
                        s.v2.abandon()?;
                    }
                    self.release_interactions(&id);
                    self.mcp.forget(&id);
                    return pending.reply.respond_with_error(self.missing(id));
                }
                let _ =
                    tokio::time::timeout(Duration::from_secs(5), pending.staged.release(&id)).await;
                if !self.sessions.contains_key(&id) {
                    let _ = step(self.rpc.call(
                        "session.detach",
                        encode_native(SessionId { session_id: &id })?,
                    ))
                    .await;
                    return pending.reply.respond_with_error(error);
                }
                pending.reply.respond_with_error(error)?;
                for (method, params) in pending.held {
                    self.deliver_notice(method, params).await?;
                }
                return self.drive_v2(id);
            }
            Ok(ready) => ready,
        };
        let retired = self.mcp.replace(&id, pending.staged);
        self.tasks.spawn(retired);
        let Ready {
            session,
            updates,
            attached,
        } = *ready;
        if let Some(Slot::Ready(previous)) = self.sessions.get_mut(&id) {
            previous.v2.activity = session.v2.activity;
            previous.v2.restored = true;
            previous.projection = session.projection;
            previous.config = session.config;
            previous.model_through = session.model_through;
            previous.question_through = session.question_through;
            previous.questions = session.questions;
            previous.title_revision = None;
        } else {
            self.sessions.insert(id.clone(), Slot::Ready(session));
        }
        for update in updates {
            self.update_v2(&id, update)?;
        }
        for (method, params) in pending.held {
            self.deliver_notice(method, params).await?;
        }
        let Some(Slot::Ready(s)) = self.sessions.get(&id) else {
            return pending.reply.respond_with_error(self.missing(id));
        };
        if !s.v2.activity.reported {
            self.update_v2(&id, s.snapshot(None))?;
        }
        let response = v2::ResumeSessionResponse::new()
            .config_options(s.config.v2_options())
            .available_commands(crate::commands::v2_commands(&s.config));
        if attached.title_revision > 0 {
            self.title(
                &id,
                attached.title,
                attached.title_revision,
                attached.title_source,
            )
            .await?;
        }
        pending.reply.respond(response)?;
        self.questions(&id);
        self.drive_v2(id)
    }
}
