use super::*;

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Disposition {
    Queued,
    Released,
    Deleted,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Receipt {
    pub(super) branch_id: String,
    pub(super) event: Box<Event>,
    pub(super) inserted: bool,
    #[serde(default)]
    pub(super) warnings: Vec<dim_agent_types::SubmitWarning>,
    pub(super) replaced_by: Option<String>,
    pub(super) state: Option<Disposition>,
}
impl Receipt {
    pub(super) fn input(&self) -> &str {
        self.replaced_by.as_deref().unwrap_or(&self.event.id)
    }
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Lookup<'a> {
    session_id: &'a str,
    submission_id: &'a str,
    across_branches: bool,
}
pub(super) async fn lookup(rpc: &Rpc, id: &str, sid: &str) -> Result<Delivery, Error> {
    #[derive(Deserialize)]
    #[serde(tag = "status", rename_all = "lowercase")]
    enum Found {
        Accepted(Receipt),
        Unknown,
    }
    let args = encode_native(Lookup {
        session_id: id,
        submission_id: sid,
        across_branches: true,
    })?;
    Ok(match rpc.typed("session.input_lookup", args).await? {
        Found::Accepted(r) => Delivery::Found(r),
        Found::Unknown => Delivery::Missing,
    })
}

pub(super) async fn lookup_after_reload(rpc: &Rpc, id: &str, sid: &str) -> Result<Delivery, Error> {
    let generation = rpc.generation();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match lookup(rpc, id, sid).await {
            Err(e)
                if e.data
                    .as_ref()
                    .is_some_and(|d| d["nativeAppError"] == "service_reloading")
                    && tokio::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(RETRY).await;
                #[cfg(feature = "testing")]
                crate::lookup_gate::pause(sid).await;
                if rpc.generation() != generation {
                    return Err(rpc::unavailable());
                }
            }
            result => return result,
        }
    }
}

pub(super) fn stop_timed_out() -> Error {
    Error::new(-32001, "Session stop timed out")
}

pub(super) async fn stop_submission(
    rpc: &Rpc,
    id: &str,
    sid: &str,
    pending_done: Option<CancellationToken>,
) -> Result<Delivery, Error> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Stop<'a> {
        session_id: &'a str,
        submission_id: &'a str,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    enum Outcome {
        Refused,
        Withdrawn,
        TurnStopped,
        None,
    }
    #[derive(Deserialize)]
    struct Reply {
        stopped: bool,
        outcome: Outcome,
    }
    let args = encode_native(Stop {
        session_id: id,
        submission_id: sid,
    })?;
    let call = async {
        let mut unchecked = false;
        for retry in [false, true] {
            let result = rpc.typed::<Reply>("session.stop", args.clone()).await;
            let live = pending_done
                .as_ref()
                .is_some_and(|done| !done.is_cancelled());
            let error = match result {
                Ok(r) if r.stopped && !matches!(r.outcome, Outcome::None) => {
                    return Ok(Delivery::Removed);
                }
                Ok(_) if !live => return Ok(Delivery::Missing),
                Ok(_) => None,
                Err(error) if !degradable(&error) || !live => return Err(error),
                Err(error) if retry => return Ok(Delivery::FailedWithdrawal(error, unchecked)),
                Err(error) => Some(error),
            };
            match lookup(rpc, id, sid).await {
                Ok(Delivery::Found(r)) if r.state != Some(Disposition::Queued) => {
                    return Ok(Delivery::Found(r));
                }
                Err(read) if !degradable(&read) => return Err(read),
                Ok(Delivery::Found(_)) => unchecked = false,
                Err(read) if error.is_none() => return Ok(Delivery::FailedWithdrawal(read, true)),
                _ => unchecked = true,
            }
            if error.is_none() {
                return Ok(Delivery::FailedWithdrawal(
                    submission_unknown(id, sid),
                    unchecked,
                ));
            }
        }
        unreachable!()
    };
    tokio::time::timeout(std::time::Duration::from_secs(30), call)
        .await
        .unwrap_or_else(|_| Err(stop_timed_out()))
}

pub(super) async fn submit(
    rpc: &Rpc,
    id: &str,
    sid: &str,
    branch: &str,
    user: UserInput,
    sent: &OnceLock<bool>,
    redirected: bool,
) -> Result<Delivery, Error> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Submit<'a> {
        #[serde(flatten)]
        lookup: Lookup<'a>,
        branch_id: &'a str,
        user: UserInput,
        mode: dim_agent_types::InputMode,
        require_default: bool,
    }
    let args = encode_native(Submit {
        lookup: Lookup {
            session_id: id,
            submission_id: sid,
            across_branches: true,
        },
        branch_id: branch,
        user,
        mode: dim_agent_types::InputMode::Queue,
        require_default: true,
    })?;
    if sent.set(true).is_err() {
        return Ok(Delivery::Aborted);
    }
    match rpc.typed::<Receipt>("session.submit", args).await {
        Ok(r) if r.state == Some(Disposition::Deleted) => Ok(Delivery::DeletedSlot),
        Ok(r) => Ok(Delivery::Submitted(r)),
        Err(e)
            if e.data
                .as_ref()
                .is_some_and(|d| d["nativeAppError"] == "submission_cancelled") =>
        {
            Ok(Delivery::DeletedSlot)
        }
        Err(e) if submission_rejected(&e) => Ok(Delivery::Rejected(e)),
        Err(e) if !degradable(&e) => Err(e),
        Err(e)
            if e.data.as_ref().is_some_and(|d| {
                matches!(
                    d["nativeAppError"].as_str(),
                    Some("branch_not_default" | "branch_ended")
                )
            }) =>
        {
            if !redirected {
                let args = encode_native(SessionId { session_id: id })?;
                let tree = rpc
                    .typed::<dim_client::wire::BranchDirectory>("session.branches", args)
                    .await;
                if let Ok(tree) = tree
                    && let Some(next) = tree.default_branch_id
                {
                    return Ok(Delivery::Redirect(next));
                }
            }
            Ok(Delivery::Rejected(e))
        }
        Err(_) => lookup_after_reload(rpc, id, sid).await,
    }
}
