use super::*;
use resume::Read;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Record {
    pub origin: Option<String>,
    pub parent_session_id: Option<String>,
    session_id: String,
    attached_clients: usize,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Filter<'a> {
    archived: &'static str,
    #[serde(flatten)]
    catalog: Option<Catalog<'a>>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Catalog<'a> {
    session_ids: [&'a str; 1],
    with_internal: bool,
    with_acp_sessions: bool,
    with_automation_sessions: bool,
}
#[derive(Deserialize)]
struct Page {
    sessions: Vec<Record>,
}
pub(super) async fn record(
    rpc: &Rpc,
    id: &str,
    child: Option<(u64, &rpc::Member)>,
) -> Result<Option<Record>, Error> {
    let catalog = child.is_some() || rpc.supports("session.catalog.sessionIds");
    let args = encode_native(Filter {
        archived: "include",
        catalog: catalog.then_some(Catalog {
            session_ids: [id],
            with_internal: true,
            with_acp_sessions: true,
            with_automation_sessions: true,
        }),
    })?;
    let rows = if catalog {
        let page: Page = match child {
            Some((generation, member)) => {
                rpc.child_request(generation, member, "session.catalog", args)
                    .await?
            }
            None => rpc.typed("session.catalog", args).await?,
        };
        page.sessions
    } else if rpc.supports("session.summaries") {
        rpc.typed("session.summaries", args).await?
    } else {
        #[derive(Serialize)]
        struct List {}
        rpc.typed("session.list", encode_native(List {})?).await?
    };
    Ok(rows.into_iter().find(|r| r.session_id == id))
}

pub(super) async fn archive_clients(rpc: &Rpc, id: &str) -> Result<Option<usize>, Error> {
    match record(rpc, id, None).await? {
        Some(row) if row.parent_session_id.is_some() => Err(Error::invalid_params()),
        row => Ok(row.map(|r| r.attached_clients)),
    }
}

async fn attached_clients(rpc: &Rpc, id: &str) -> Result<usize, Error> {
    record(rpc, id, None)
        .await?
        .map(|row| row.attached_clients)
        .ok_or_else(|| Error::new(-32001, "Session attachment count unavailable"))
}

pub(super) async fn archive_detached(rpc: &Rpc, id: &str) -> Result<Value, Error> {
    let generation = rpc.generation();
    let mut delay = std::time::Duration::from_millis(1);
    loop {
        let result = Gateway::require_inactive(rpc, "session.archive", id).await;
        if delay > RETRY
            || !result.as_ref().is_err_and(|e| {
                e.data
                    .as_ref()
                    .is_some_and(|d| d["nativeAppError"] == "session_active")
            })
            || attached_clients(rpc, id).await? != 0
        {
            return result;
        }
        tokio::time::sleep(delay).await;
        if rpc.generation() != generation {
            return Err(rpc::unavailable());
        }
        delay *= 2;
    }
}

async fn owned_turn(
    rpc: &Rpc,
    target: &Target<'_>,
    submitted: &HashSet<String>,
) -> Result<Option<String>, Error> {
    let state: TurnRead = rpc
        .typed("session.turn.get", encode_native(target)?)
        .await?;
    if state.branch_id != target.branch_id {
        return Err(Error::internal_error());
    }
    let Some(turn) = state.turn.filter(|turn| !turn.ended) else {
        return Ok(None);
    };
    #[cfg(feature = "testing")]
    crate::lookup_gate::pause(&format!("ownership:{}", target.session_id)).await;
    let mut pending = Read::new(target.session_id, target.branch_id);
    let mut opening = HashSet::new();
    let mut model_turn = None;
    resume::scan(
        rpc,
        target.session_id,
        target.branch_id,
        turn.sequence,
        state.through,
        |event| match event.content {
            EventContent::InputConsumed(input) => {
                pending.through.get_or_insert(event.sequence - 1);
                opening.insert(input.input_id);
                false
            }
            EventContent::ModelStart(start) => {
                model_turn = Some(start.turn_id);
                true
            }
            _ => false,
        },
    )
    .await?;
    if model_turn.as_ref() != Some(&turn.turn_id) || opening.is_disjoint(submitted) {
        return Ok(None);
    }
    opening.retain(|id| !submitted.contains(id));
    while !opening.is_empty() {
        let page: PendingInputs = rpc
            .typed("session.input.pending", encode_native(&pending)?)
            .await?;
        let more = pending.advance(page.branch_id, page.through, page.next)?;
        for input in page.inputs {
            if opening.remove(&input.input_id) && input.mode != dim_agent_types::InputMode::Append {
                return Ok(None);
            }
        }
        if !more {
            break;
        }
    }
    Ok(opening.is_empty().then_some(turn.turn_id))
}

fn settled<T>(result: Result<T, Error>) -> Result<(), Error> {
    match result {
        Err(e) if e.code == Error::method_not_found().code => Ok(()),
        Err(e)
            if !matches!(
                e.data.as_ref().and_then(|d| d["nativeAppError"].as_str()),
                Some("branch_ended" | "exec_task_unknown" | "team_member_not_found")
            ) =>
        {
            Err(e)
        }
        _ => Ok(()),
    }
}

async fn members(rpc: &Rpc, target: &Target<'_>) -> Result<(), Error> {
    Stops::default().members(rpc, target).await
}

async fn commands(rpc: &Rpc, target: &Target<'_>) -> Result<(), Error> {
    Stops::default().commands(rpc, target).await
}

async fn shells(rpc: &Rpc, session_id: &str) -> Result<(), Error> {
    Stops::default().shells(rpc, session_id).await
}

#[derive(Default)]
struct Stops {
    pending: bool,
    delegations: HashSet<String>,
    tasks: HashSet<String>,
    shells: HashSet<String>,
}

impl Stops {
    async fn members(&mut self, rpc: &Rpc, target: &Target<'_>) -> Result<(), Error> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Cancel<'a> {
            #[serde(flatten)]
            target: &'a Target<'a>,
            member_session_id: String,
        }
        let mut read = Read::new(target.session_id, target.branch_id);
        let mut members = HashSet::new();
        loop {
            let page: PendingDelegations = rpc
                .typed("session.collaboration.pending", encode_native(&read)?)
                .await?;
            for request in page.requests {
                self.pending = true;
                if let Some(dim_agent_types::CollaborationDelivery::Ok { session_id, .. }) =
                    request.delivery
                    && self.delegations.insert(request.event_id)
                {
                    members.insert(session_id);
                }
            }
            if !read.advance(page.branch_id, page.through, page.next)? {
                break;
            }
        }
        for member_session_id in members {
            let args = encode_native(Cancel {
                target,
                member_session_id,
            })?;
            settled(rpc.call("session.collaboration.cancel", args).await)?;
        }
        Ok(())
    }

    async fn commands(&mut self, rpc: &Rpc, target: &Target<'_>) -> Result<(), Error> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Stop<'a> {
            #[serde(flatten)]
            target: &'a Target<'a>,
            task_id: String,
        }
        for task in Read::new(target.session_id, target.branch_id)
            .tasks(rpc)
            .await?
        {
            self.pending = true;
            if !self.tasks.insert(task.task_id.clone()) {
                continue;
            }
            let args = encode_native(Stop {
                target,
                task_id: task.task_id,
            })?;
            settled(rpc.call("session.exec.stop", args).await)?;
        }
        Ok(())
    }

    async fn stop_loops(&mut self, rpc: &Rpc, target: &Target<'_>) -> Result<(), Error> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Stop<'a> {
            session_id: &'a str,
            loop_id: &'a str,
        }
        let list: crate::commands::LoopList = rpc
            .typed("session.loop.list", encode_native(target)?)
            .await?;
        for loop_id in list.live_ids() {
            self.pending = true;
            let args = encode_native(Stop {
                session_id: target.session_id,
                loop_id,
            })?;
            rpc.call("session.loop.stop", args).await?;
        }
        Ok(())
    }

    async fn shells(&mut self, rpc: &Rpc, session_id: &str) -> Result<(), Error> {
        #[derive(Deserialize, Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Run {
            run_id: String,
        }
        #[derive(Deserialize)]
        struct Runs {
            runs: Vec<Run>,
        }
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Stop<'a> {
            session_id: &'a str,
            #[serde(flatten)]
            run: Run,
        }
        let list: Runs = rpc
            .typed("shell.list", encode_native(SessionId { session_id })?)
            .await?;
        for run in list.runs {
            self.pending = true;
            if !self.shells.insert(run.run_id.clone()) {
                continue;
            }
            rpc.call("shell.stop", encode_native(Stop { session_id, run })?)
                .await?;
        }
        Ok(())
    }

    async fn interrupt(
        &mut self,
        rpc: &Rpc,
        target: &Target<'_>,
        first: bool,
    ) -> Result<(), Error> {
        let state: TurnRead = rpc
            .typed("session.turn.get", encode_native(target)?)
            .await?;
        if state.branch_id != target.branch_id {
            return Err(Error::internal_error());
        }
        let running = state.turn.is_some_and(|turn| !turn.ended);
        if first || running {
            self.pending |= running;
            rpc.call("session.stop", encode_native(target)?).await?;
        }
        Ok(())
    }
}

async fn stop_for_archive(rpc: &Rpc, id: &str, methods: &HashSet<String>) -> Result<(), Error> {
    let mut stops = Stops::default();
    let mut first = true;
    loop {
        let tree = resume::directory(rpc, id).await?;
        if first && attached_clients(rpc, id).await? != 1 {
            return Err(busy());
        }
        let open: Vec<_> = tree
            .branches
            .iter()
            .filter(|b| b.state == "open")
            .map(|b| Target {
                session_id: id,
                branch_id: &b.branch_id,
            })
            .collect();
        let mut goals = Vec::new();
        if methods.contains("session.goal.get") && methods.contains("session.goal.pause") {
            for target in &open {
                settled(read_goal(rpc, id, target.branch_id, 0).await.map(|read| {
                    if read
                        .goal
                        .is_some_and(|g| g.status == dim_agent_types::GoalViewStatus::Active)
                    {
                        goals.push(target.branch_id);
                    }
                }))?;
            }
        }
        if first && attached_clients(rpc, id).await? != 1 {
            return Err(busy());
        }
        stops.pending = !goals.is_empty();
        if methods.contains("session.loop.list") && methods.contains("session.loop.stop") {
            for target in &open {
                settled(stops.stop_loops(rpc, target).await).map_err(|mut error| {
                    error.message = "Could not read Session loop records".into();
                    error
                })?;
            }
        }
        for branch in goals {
            settled(change_goal(rpc, id, branch, ActionName::Pause, None).await)?;
        }
        stops.pending |= withdraw_queued(rpc, &open).await?;
        for target in &open {
            settled(stops.interrupt(rpc, target, first).await)?;
        }
        for target in &open {
            if methods.contains("session.collaboration.pending")
                && methods.contains("session.collaboration.cancel")
            {
                settled(stops.members(rpc, target).await)?;
            }
            if methods.contains("session.exec.pending") && rpc.supports("session.exec.stop") {
                settled(stops.commands(rpc, target).await)?;
            }
        }
        if methods.contains("shell.list") && methods.contains("shell.stop") {
            stops.shells(rpc, id).await?;
        }
        if !stops.pending {
            return Ok(());
        }
        first = false;
        tokio::time::sleep(RETRY).await;
    }
}

async fn withdraw_queued(rpc: &Rpc, open: &[Target<'_>]) -> Result<bool, Error> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Withdraw<'a> {
        #[serde(flatten)]
        target: &'a Target<'a>,
        input_id: String,
    }
    let mut found = false;
    for target in open {
        let mut read = Read::new(target.session_id, target.branch_id);
        loop {
            let page: PendingInputs = rpc
                .typed("session.input.pending", encode_native(&read)?)
                .await?;
            let more = read.advance(page.branch_id, page.through, page.next)?;
            for input in page.inputs {
                if input.applied || input.mode != dim_agent_types::InputMode::Queue {
                    continue;
                }
                found = true;
                let args = encode_native(Withdraw {
                    target,
                    input_id: input.input_id,
                })?;
                rpc.call("session.input.withdraw", args).await?;
            }
            if !more {
                break;
            }
        }
    }
    Ok(found)
}

async fn stop(
    rpc: &Rpc,
    id: &str,
    methods: &HashSet<String>,
    submitted: &HashSet<String>,
) -> Result<(), Error> {
    let tree = resume::directory(rpc, id).await?;
    let mut clients = attached_clients(rpc, id).await?;
    let open: Vec<_> = tree
        .branches
        .iter()
        .filter(|b| b.state == "open")
        .map(|b| Target {
            session_id: id,
            branch_id: &b.branch_id,
        })
        .collect();
    let mut active_goals = Vec::new();
    if clients == 1
        && methods.contains("session.goal.get")
        && methods.contains("session.goal.pause")
    {
        for target in &open {
            settled(
                async {
                    let goal = read_goal(rpc, id, target.branch_id, 0).await?;
                    if goal
                        .goal
                        .is_some_and(|g| g.status == dim_agent_types::GoalViewStatus::Active)
                    {
                        active_goals.push(target.branch_id);
                    }
                    Ok(())
                }
                .await,
            )?;
        }
    }
    if clients == 1 {
        clients = attached_clients(rpc, id).await?;
    }
    let shared_session = clients > 1;
    if clients == 0 || shared_session && submitted.is_empty() {
        return Ok(());
    }
    if !shared_session {
        for branch in active_goals {
            settled(change_goal(rpc, id, branch, ActionName::Pause, None).await)?;
        }
    }
    for target in &open {
        settled(
            async {
                let turn = if shared_session {
                    let Some(turn) = owned_turn(rpc, target, submitted).await? else {
                        return Ok(());
                    };
                    Some(turn)
                } else {
                    None
                };
                let request = prompts::StopRequest {
                    target: Target {
                        session_id: id,
                        branch_id: target.branch_id,
                    },
                    turn_id: turn.as_deref(),
                };
                rpc.call("session.stop", encode_native(request)?).await?;
                Ok(())
            }
            .await,
        )?;
    }
    if shared_session {
        return Ok(());
    }
    for target in &open {
        settled(rpc.call("session.idle", encode_native(target)?).await)?;
    }
    if methods.contains("session.collaboration.pending")
        && methods.contains("session.collaboration.cancel")
    {
        for target in &open {
            settled(members(rpc, target).await)?;
        }
    }
    if methods.contains("session.exec.pending") && rpc.supports("session.exec.stop") {
        for target in &open {
            settled(commands(rpc, target).await)?;
        }
    }
    if methods.contains("shell.list") && methods.contains("shell.stop") {
        shells(rpc, id).await?;
    }
    for target in &open {
        settled(rpc.call("session.idle", encode_native(target)?).await)?;
    }
    Ok(())
}

impl Gateway {
    pub(super) fn close_deadline(&self, id: &str) -> tokio::time::Instant {
        let at = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
        let id = id.to_owned();
        self.spawn(async move {
            tokio::time::sleep_until(at).await;
            Work::CloseDeadline(id, at)
        });
        at
    }
    pub(super) fn shutdown_session(&self, id: String) -> Result<(), Error> {
        let Some(Slot::Ready(s)) = self.sessions.get(&id) else {
            return Ok(());
        };
        let rpc = self.rpc.clone();
        let method = self.closing[&id].method;
        let deadline = self.closing[&id].deadline;
        let cancel = self.closing[&id].stop.token().clone();
        let mcp = self.mcp.clone();
        let methods = s.config.methods.clone();
        let submitted = s.v2.submitted.clone();
        let pending = s.prompt.as_ref().map(|p| p.submitted.clone()).or_else(|| {
            s.command
                .as_ref()
                .filter(|c| !c.compact)
                .map(|c| c.finished.clone())
        });
        let args = encode_native(SessionId { session_id: &id })?;
        self.spawn(async move {
            let shutdown = async {
                if let Some(pending) = pending {
                    pending.cancelled().await;
                }
                if method == "session.archive" {
                    stop_for_archive(&rpc, &id, &methods).await?;
                } else if method != "session.delete" {
                    stop(&rpc, &id, &methods, &submitted).await?;
                }
                mcp.release(&id).await;
                if method != "session.delete" {
                    Ok(None)
                } else {
                    rpc.call(method, args.clone()).await.map(Some)
                }
            };
            let shutdown = tokio::select! {
                biased;
                ()=cancel.cancelled()=>Ok(Err(busy())),
                result=tokio::time::timeout_at(deadline, shutdown)=>result,
            };
            let result = match shutdown {
                Err(_) => Err(Error::new(-32001, "Session close timed out")),
                Ok(Err(e)) => Err(e),
                Ok(Ok(Some(value))) => Ok(value),
                Ok(Ok(None)) => rpc.call("session.detach", args).await,
            };
            Work::Closed {
                id,
                stop: cancel,
                result,
            }
        });
        Ok(())
    }
}
