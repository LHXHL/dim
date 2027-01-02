use super::*;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Fork<'a> {
    session_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    cwd: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    branch_id: Option<&'a str>,
    at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    expected_config: Option<SessionConfigExpectation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    append_system_prompt: Option<String>,
    #[serde(skip_serializing_if = "<[PathBuf]>::is_empty")]
    additional_directories: &'a [PathBuf],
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

impl Gateway {
    pub(super) fn fork_branch(&self, rpc: &Rpc, id: &str) -> Option<String> {
        if !rpc.supports("session.branch_set_default") {
            return Some(ROOT_BRANCH_ID.to_owned());
        }
        let session = match self.sessions.get(id)? {
            Slot::Ready(session) => session.as_ref(),
            Slot::Loading(loading) => loading.previous.as_deref()?,
        };
        Some(session.projection.branch.clone())
    }
}

pub(super) async fn create(
    rpc: &Rpc,
    source: SessionInfo,
    viewed: Option<String>,
    turn_id: Option<&str>,
    expected_config: Option<SessionConfigExpectation>,
    admission: Arc<RwLock<()>>,
    (cwd, append_system_prompt, additional_directories): (&str, Option<String>, &[PathBuf]),
) -> Result<(Created, OwnedRwLockReadGuard<()>), Error> {
    let cwd = (source.cwd != cwd).then_some(cwd);
    if cwd.is_some() && !rpc.supports("session.fork.cwd") {
        return Err(Error::invalid_params());
    }
    if append_system_prompt.is_some() {
        system_prompt::target(
            source.agent_id.as_deref(),
            source.parent_session_id.is_some(),
        )?;
    }
    let session_id = source.session_id.as_str();
    let branch = viewed.or_else(|| source.branches.map(|summary| summary.default_branch_id));
    let tree = if branch.is_none() && rpc.supports("session.branches") {
        Some(resume::directory(rpc, session_id).await?)
    } else {
        None
    };
    let branch = branch
        .or_else(|| tree.as_ref()?.default_branch_id.clone())
        .ok_or_else(|| Error::new(-32001, "App Server did not identify the default branch"))?;
    if branch != ROOT_BRANCH_ID && !rpc.supports("session.fork.branch") {
        return Err(Error::new(
            -32001,
            "App Server lacks session.fork.branch required to fork the selected branch",
        ));
    }
    let at = cut(
        rpc,
        TurnQuery {
            session_id,
            branch_id: &branch,
            turn_id,
            through: None,
        },
    )
    .await?;
    let (branch, at) = if let Some(at) = at {
        (branch, at)
    } else {
        if branch == ROOT_BRANCH_ID {
            return Err(Error::invalid_params());
        }
        let directory = match tree {
            Some(tree) => tree,
            None => resume::directory(rpc, session_id).await?,
        };
        let (ancestors, _) = ancestor_segments(&directory, &branch);
        let inherited = ancestors
            .into_iter()
            .filter(|segment| segment.branch_id != ROOT_BRANCH_ID)
            .map(|segment| (segment.branch_id, Some(segment.cut)));
        let mut found = None;
        for (parent, through) in inherited.chain([(ROOT_BRANCH_ID.to_owned(), None)]) {
            if let Some(at) = cut(
                rpc,
                TurnQuery {
                    session_id,
                    branch_id: &parent,
                    turn_id,
                    through,
                },
            )
            .await?
            {
                found = Some((parent, at));
                break;
            }
        }
        found.ok_or_else(Error::invalid_params)?
    };
    #[cfg(feature = "testing")]
    if append_system_prompt.is_some() || !additional_directories.is_empty() {
        crate::lookup_gate::pause(&format!("cut:{session_id}")).await;
    }
    let params = encode_native(Fork {
        session_id,
        cwd,
        branch_id: (branch != ROOT_BRANCH_ID).then_some(&branch),
        at,
        expected_config,
        append_system_prompt,
        additional_directories,
    })?;
    let guard = admission.read_owned().await;
    let created = rpc.typed("session.fork", params).await?;
    Ok((created, guard))
}
