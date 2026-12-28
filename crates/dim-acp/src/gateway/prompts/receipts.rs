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
    event: Box<Event>,
    pub(super) inserted: bool,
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

pub(super) fn input_args(id: &str, branch: &str, input: &str) -> Result<Value, Error> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct InputTarget<'a> {
        #[serde(flatten)]
        target: Target<'a>,
        input_id: &'a str,
    }
    encode_native(InputTarget {
        target: Target {
            session_id: id,
            branch_id: branch,
        },
        input_id: input,
    })
}

pub(super) async fn withdraw(
    rpc: &Rpc,
    id: &str,
    sid: &str,
    branch: &str,
    input: &str,
) -> Result<Delivery, Error> {
    let args = input_args(id, branch, input)?;
    let mut unchecked = false;
    for retry in [false, true] {
        let result = rpc.call("session.input.withdraw", args.clone()).await;
        if result.as_ref().is_ok_and(|r| r["status"] == "deleted") {
            return Ok(Delivery::Removed);
        }
        if retry && let Err(error) = result {
            return Ok(Delivery::FailedWithdrawal(error, unchecked));
        }
        match lookup(rpc, id, sid).await {
            Ok(Delivery::Found(r))
                if r.input() != input || r.state != Some(Disposition::Queued) =>
            {
                return Ok(Delivery::Found(r));
            }
            Ok(Delivery::Found(_)) => unchecked = false,
            _ => unchecked = true,
        }
    }
    Ok(Delivery::FailedWithdrawal(
        submission_unknown(id, sid),
        unchecked,
    ))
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
        Ok(r) => Ok(Delivery::Found(r)),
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
