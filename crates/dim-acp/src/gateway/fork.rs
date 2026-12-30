use super::*;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TurnQuery<'a> {
    session_id: &'a str,
    branch_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    turn_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    through: Option<u64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Fork<'a> {
    session_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    branch_id: Option<&'a str>,
    at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    expected_config: Option<SessionConfigExpectation>,
}

async fn cut(rpc: &Rpc, query: TurnQuery<'_>) -> Result<Option<u64>, Error> {
    let state: TurnRead = rpc
        .typed("session.turn.get", encode_native(&query)?)
        .await?;
    if state.branch_id != query.branch_id {
        return Err(Error::new(-32001, "App Server returned a different branch"));
    }
    let Some(id) = query.turn_id else {
        return Ok(Some(state.through));
    };
    let Some(turn) = state.turn else {
        return Ok(None);
    };
    if !turn.ended || turn.turn_id != id || turn.sequence > state.through {
        return Err(Error::invalid_params());
    }
    Ok(Some(turn.sequence))
}

pub(super) async fn create(
    rpc: &Rpc,
    source: SessionInfo,
    turn_id: Option<&str>,
    expected_config: Option<SessionConfigExpectation>,
    admission: Arc<RwLock<()>>,
) -> Result<(Created, OwnedRwLockReadGuard<()>), Error> {
    let session_id = source.session_id.as_str();
    let tree = if source.branches.is_none() && rpc.supports("session.branches") {
        Some(resume::directory(rpc, session_id).await?)
    } else {
        None
    };
    let default = source
        .branches
        .map(|summary| summary.default_branch_id)
        .or_else(|| tree.as_ref()?.default_branch_id.clone());
    let default = match default {
        Some(id) => id,
        None if !rpc.supports("session.branch_set_default")
            && tree.as_ref().is_none_or(|directory| {
                directory
                    .branches
                    .iter()
                    .all(|b| b.branch_id == ROOT_BRANCH_ID)
            }) =>
        {
            ROOT_BRANCH_ID.to_owned()
        }
        None => {
            return Err(Error::new(
                -32001,
                "App Server did not identify the default branch",
            ));
        }
    };
    if default != ROOT_BRANCH_ID && !rpc.supports("session.fork.branch") {
        return Err(Error::new(
            -32001,
            "App Server lacks session.fork.branch required to fork the default branch",
        ));
    }
    let at = cut(
        rpc,
        TurnQuery {
            session_id,
            branch_id: &default,
            turn_id,
            through: None,
        },
    )
    .await?;
    let (branch, at) = if let Some(at) = at {
        (default, at)
    } else {
        if default == ROOT_BRANCH_ID {
            return Err(Error::invalid_params());
        }
        let directory = match tree {
            Some(tree) => tree,
            None => resume::directory(rpc, session_id).await?,
        };
        let (ancestors, _) = ancestor_segments(&directory, &default);
        let mut found = None;
        for segment in ancestors {
            if let Some(at) = cut(
                rpc,
                TurnQuery {
                    session_id,
                    branch_id: &segment.branch_id,
                    turn_id,
                    through: Some(segment.cut),
                },
            )
            .await?
            {
                found = Some((segment.branch_id, at));
                break;
            }
        }
        found.ok_or_else(Error::invalid_params)?
    };
    let params = encode_native(Fork {
        session_id,
        branch_id: (branch != ROOT_BRANCH_ID).then_some(&branch),
        at,
        expected_config,
    })?;
    let guard = admission.read_owned().await;
    let created = rpc.typed("session.fork", params).await?;
    Ok((created, guard))
}
