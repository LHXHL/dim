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
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Cancel<'a> {
        #[serde(flatten)]
        target: &'a Target<'a>,
        member_session_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        append_report_for: Option<String>,
    }
    let mut rpc = rpc.clone();
    rpc.pin_connection()?;
    let append = rpc.supports("session.collaboration.cancel.appendReportFor");
    let mut read = Read::new(target.session_id, target.branch_id);
    let mut members = HashMap::new();
    loop {
        let page: PendingDelegations = rpc
            .typed("session.collaboration.pending", encode_native(&read)?)
            .await?;
        for request in page.requests {
            if let Some(dim_agent_types::CollaborationDelivery::Ok { session_id, .. }) =
                request.delivery
            {
                members.insert(session_id, request.event_id);
            }
        }
        if !read.advance(page.branch_id, page.through, page.next)? {
            break;
        }
    }
    for (member_session_id, event_id) in members {
        let args = encode_native(Cancel {
            target,
            member_session_id,
            append_report_for: append.then_some(event_id),
        })?;
        settled(rpc.call("session.collaboration.cancel", args).await)?;
    }
    Ok(())
}

async fn commands(rpc: &Rpc, target: &Target<'_>) -> Result<(), Error> {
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
        let args = encode_native(Stop {
            target,
            task_id: task.task_id,
        })?;
        settled(rpc.call("session.exec.stop", args).await)?;
    }
    Ok(())
}

async fn shells(rpc: &Rpc, session_id: &str) -> Result<(), Error> {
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
        rpc.call("shell.stop", encode_native(Stop { session_id, run })?)
            .await?;
    }
    Ok(())
}

async fn stop_loops(rpc: &Rpc, target: &Target<'_>) -> Result<(), Error> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Stop<'a> {
        session_id: &'a str,
        loop_id: &'a str,
    }
    let list: crate::commands::LoopList = rpc
        .typed("session.loop.list", encode_native(target)?)
        .await
        .map_err(|mut error| {
            error.message = "Could not read Session loop records".into();
            error
        })?;
    for loop_id in list.live_ids() {
        let args = encode_native(Stop {
            session_id: target.session_id,
            loop_id,
        })?;
        rpc.call("session.loop.stop", args).await?;
    }
    Ok(())
}

async fn withdraw_queued(rpc: &Rpc, open: &[Target<'_>]) -> Result<(), Error> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Withdraw<'a> {
        #[serde(flatten)]
        target: &'a Target<'a>,
        input_id: String,
    }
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
    Ok(())
}

async fn stop(
    rpc: &Rpc,
    id: &str,
    methods: &HashSet<String>,
    submitted: &HashSet<String>,
    archive: bool,
) -> Result<(), Error> {
    let tree = resume::directory(rpc, id).await?;
    let mut clients = if archive {
        1
    } else {
        attached_clients(rpc, id).await?
    };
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
    if !archive && clients == 1 {
        clients = attached_clients(rpc, id).await?;
    }
    let shared_session = clients > 1;
    if clients == 0 || shared_session && submitted.is_empty() {
        return Ok(());
    }
    if archive && methods.contains("session.loop.list") && methods.contains("session.loop.stop") {
        for target in &open {
            stop_loops(rpc, target).await?;
        }
    }
    if !shared_session {
        for branch in active_goals {
            settled(change_goal(rpc, id, branch, ActionName::Pause, None).await)?;
        }
    }
    if archive {
        withdraw_queued(rpc, &open).await?;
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
            #[cfg(feature = "testing")]
            crate::lookup_gate::pause(&format!("members-cancelled:{id}")).await;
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
    pub(super) fn close_v2(&self, id: String) -> Result<(), Error> {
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
        let pending = if method == "session.archive" {
            if let Some(prompt) = &s.prompt
                && prompt.input.is_none()
                && prompt
                    .goal
                    .as_ref()
                    .is_none_or(|run| run.sequence.is_none())
            {
                prompt
                    .admission
                    .invalidate_or_wait()
                    .map(|pending| (pending, Some(prompt.submission.clone())))
            } else {
                s.command
                    .as_ref()
                    .and_then(|c| c.admission.invalidate_or_wait())
                    .map(|pending| (pending, None))
            }
        } else {
            None
        };
        let args = encode_native(SessionId { session_id: &id })?;
        self.spawn(async move {
            let shutdown = async {
                if let Some((pending, submission)) = pending {
                    pending.finished.cancelled().await;
                    if !pending.write.outcome_known() {
                        return Err(match submission {
                            Some(sid) => submission_unknown(&id, &sid),
                            None => command_unknown(),
                        });
                    }
                }
                if method != "session.delete" {
                    stop(&rpc, &id, &methods, &submitted, method == "session.archive").await?;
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
