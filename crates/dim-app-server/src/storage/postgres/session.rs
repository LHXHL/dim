use super::{
    PostgresStorage, agents, append_batch, catalog, db_error, fork_branch_timeline, fork_timeline,
    insert_root,
};
use crate::protocol::SessionOrigin;
use crate::storage::sqlite::LaunchKeyInput;
use crate::storage::timeline::{output_root_destinations, shares_output_directory};
use crate::storage::{WorktreeDirectory, WorktreeDirectoryRecord, WorktreeOrigin, WorktreeUsage};
use dim_agent_runtime::{AgentError, Result, SessionConfig, StoredEvent, TimelineKey};
use dim_agent_types::{
    ROOT_BRANCH_ID,
    grant::{GrantKind, GrantMode, SessionGrant, WorkspaceGrant},
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio_postgres::Transaction;
use tokio_util::sync::CancellationToken;

fn now_ms() -> Result<i64> {
    i64::try_from(dim_agent_runtime::core::unix_millis())
        .map_err(|e| AgentError::Storage(e.to_string()))
}

async fn begin_fork(
    db: &PostgresStorage,
    tx: &Transaction<'_>,
    source: &str,
    dest: &str,
    config: &str,
) -> Result<()> {
    tx.query_opt(
        "SELECT 1 FROM agent_sessions WHERE session_id=$1 FOR UPDATE",
        &[&source],
    )
    .await
    .map_err(db_error)?
    .ok_or_else(|| AgentError::Closed(source.into()))?;
    insert_session(db, tx, dest, config, None, SessionOrigin::Client).await?;
    tx.execute(
        "INSERT INTO session_owners(session_id, agent_id, protocol_version)
         SELECT $2, agent_id, protocol_version FROM session_owners WHERE session_id=$1",
        &[&source, &dest],
    )
    .await
    .map_err(db_error)?;
    Ok(())
}

async fn finish_fork(tx: &Transaction<'_>, source: &str, dest: &str) -> Result<()> {
    tx.execute(
        "INSERT INTO session_file_owners(session_id, file_id)
         SELECT $2, file_id FROM session_file_owners WHERE session_id=$1",
        &[&source, &dest],
    )
    .await
    .map_err(db_error)?;
    tx.execute(
        "INSERT INTO session_output_owners(session_id, path)
         SELECT $2, path FROM session_output_owners WHERE session_id=$1",
        &[&source, &dest],
    )
    .await
    .map_err(db_error)?;
    catalog::refresh(tx, dest, ROOT_BRANCH_ID).await
}

pub(super) async fn insert_session(
    db: &PostgresStorage,
    tx: &Transaction<'_>,
    id: &str,
    config: &str,
    leader: Option<&str>,
    origin: SessionOrigin,
) -> Result<()> {
    dim_agent_runtime::check_new_session_id(id)?;
    tx.query_one(
        "SELECT pg_advisory_xact_lock(hashtextextended(lower($1 COLLATE \"C\"), 0))",
        &[&id],
    )
    .await
    .map_err(db_error)?;
    let conflicts = tx
        .query(
            "SELECT session_id FROM agent_sessions
         WHERE lower(session_id COLLATE \"C\") = lower($1 COLLATE \"C\")",
            &[&id],
        )
        .await
        .map_err(db_error)?;
    if conflicts.iter().any(|r| r.get::<_, &str>(0) == id) {
        return Err(AgentError::Storage(format!(
            "Session id {id} already exists"
        )));
    }
    if !conflicts.is_empty() {
        return Err(AgentError::InvalidInput(format!(
            "Session id {id} differs from a stored one only by case"
        )));
    }
    let legacy = tx.query(
        "SELECT session_id FROM agent_sessions WHERE session_id COLLATE \"C\" ~ '[^A-Za-z0-9_-]'",
        &[],
    ).await.map_err(db_error)?;
    if !legacy.is_empty() {
        let path = db
            .output_root
            .get()
            .ok_or_else(|| {
                AgentError::Storage("Session output root is required for legacy Session IDs".into())
            })?
            .clone();
        let root = tokio::task::spawn_blocking(move || output_root_destinations(&path))
            .await
            .map_err(|e| AgentError::Storage(e.to_string()))?;
        for row in legacy {
            let stored: &str = row.get(0);
            if shares_output_directory(&root, stored, id) {
                return Err(AgentError::InvalidInput(format!(
                    "Session id {id} would share an output directory with stored Session {stored}"
                )));
            }
        }
    }
    let parsed: serde_json::Value = serde_json::from_str(config)
        .map_err(|_| AgentError::Storage("invalid Session configuration".into()))?;
    let member = parsed["collaborationRole"].as_str() == Some("member");
    tx.execute(
        "INSERT INTO agent_sessions(session_id, config, created_at_ms, leader_session_id, origin, is_member)
         VALUES ($1, $2, $3, $4, $5, $6)",
        &[&id, &config, &now_ms()?, &leader, &origin.as_str(), &member],
    )
    .await
    .map_err(db_error)?;
    insert_root(tx, id).await?;
    catalog::create(tx, id, &parsed).await
}

pub(super) async fn delete_session(
    tx: &Transaction<'_>,
    id: &str,
    publish_launch: bool,
) -> Result<bool> {
    tx.execute(
        "UPDATE worktree_directories d SET last_used_at_ms=$2 FROM session_worktrees w
         WHERE w.session_id=$1 AND d.repository=w.repository AND d.root=w.root",
        &[&id, &now_ms()?],
    )
    .await
    .map_err(db_error)?;
    if publish_launch {
        tx.execute(
            "UPDATE session_launch_keys SET published=TRUE WHERE session_id=$1",
            &[&id],
        )
        .await
        .map_err(db_error)?;
    } else {
        tx.execute(
            "DELETE FROM session_launch_keys WHERE session_id=$1 AND NOT published",
            &[&id],
        )
        .await
        .map_err(db_error)?;
    }
    tx.execute(
        "UPDATE agent_sessions SET leader_session_id=NULL WHERE leader_session_id=$1 AND NOT is_member",
        &[&id],
    ).await.map_err(db_error)?;
    Ok(tx
        .execute("DELETE FROM agent_sessions WHERE session_id=$1", &[&id])
        .await
        .map_err(db_error)?
        != 0)
}

async fn write_worktree(
    tx: &Transaction<'_>,
    session: &str,
    repository: &str,
    root: &str,
    subtree: &str,
    source: Option<&str>,
    now: i64,
) -> Result<()> {
    tx.execute(
        "INSERT INTO worktree_directories(repository, root, last_used_at_ms) VALUES ($1,$2,$3)
         ON CONFLICT(repository, root) DO UPDATE SET last_used_at_ms=excluded.last_used_at_ms",
        &[&repository, &root, &now],
    )
    .await
    .map_err(db_error)?;
    tx.execute(
        "INSERT INTO session_worktrees(session_id, repository, root, subtree, source_cwd)
         VALUES ($1,$2,$3,$4,$5) ON CONFLICT(session_id, repository, root) DO UPDATE SET
         subtree=excluded.subtree, source_cwd=coalesce(excluded.source_cwd,session_worktrees.source_cwd)",
        &[&session, &repository, &root, &subtree, &source],
    ).await.map_err(db_error)?;
    Ok(())
}

impl PostgresStorage {
    pub async fn open_url_file(file: &Path) -> Result<Arc<Self>> {
        Self::connect_url_file(file, true).await
    }

    pub(crate) async fn prepare_url_file(file: &Path) -> Result<Arc<Self>> {
        Self::connect_url_file(file, false).await
    }

    async fn connect_url_file(file: &Path, admit: bool) -> Result<Arc<Self>> {
        let url = tokio::fs::read_to_string(file).await.map_err(|e| {
            AgentError::Storage(format!("cannot read PostgreSQL connection file: {e}"))
        })?;
        Self::connect(url.trim(), admit).await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the creation fields commit in one transaction"
    )]
    pub(in crate::storage) async fn create_owned(
        &self,
        session: &str,
        config: &SessionConfig,
        agent: &str,
        protocol: u32,
        leader: Option<&str>,
        origin: SessionOrigin,
        worktree: Option<&(String, String, String, String, i64)>,
        launch: Option<&LaunchKeyInput>,
    ) -> Result<()> {
        let config =
            serde_json::to_string(config).map_err(|e| AgentError::Storage(e.to_string()))?;
        let protocol =
            i32::try_from(protocol).map_err(|e| AgentError::InvalidInput(e.to_string()))?;
        let mut client = self.client().await?;
        let tx = client.transaction().await.map_err(db_error)?;
        insert_session(self, &tx, session, &config, leader, origin).await?;
        tx.execute(
            "INSERT INTO session_owners(session_id,agent_id,protocol_version) VALUES($1,$2,$3)",
            &[&session, &agent, &protocol],
        )
        .await
        .map_err(db_error)?;
        if let Some((repository, root, subtree, source, now)) = worktree {
            write_worktree(&tx, session, repository, root, subtree, Some(source), *now).await?;
        }
        if let Some(launch) = launch {
            agents::record_launch_key(&tx, session, launch).await?;
        }
        tx.commit().await.map_err(db_error)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the imported Session fields commit in one atomic transaction"
    )]
    pub(in crate::storage) async fn import_session(
        &self,
        session: &str,
        config: &SessionConfig,
        agent: &str,
        protocol: u32,
        origin: SessionOrigin,
        title: Option<&str>,
        records: &[StoredEvent],
        launch: Option<&LaunchKeyInput>,
    ) -> Result<()> {
        let config =
            serde_json::to_string(config).map_err(|e| AgentError::Storage(e.to_string()))?;
        let protocol =
            i32::try_from(protocol).map_err(|e| AgentError::InvalidInput(e.to_string()))?;
        let mut client = self.client().await?;
        let tx = client.transaction().await.map_err(db_error)?;
        insert_session(self, &tx, session, &config, None, origin).await?;
        tx.execute(
            "INSERT INTO session_owners(session_id,agent_id,protocol_version) VALUES($1,$2,$3)",
            &[&session, &agent, &protocol],
        )
        .await
        .map_err(db_error)?;
        if !records.is_empty() {
            let key = TimelineKey {
                session_id: session.to_owned(),
                branch_id: ROOT_BRANCH_ID.to_owned(),
            };
            append_batch(&tx, &key, records).await?;
        }
        catalog::refresh(&tx, session, ROOT_BRANCH_ID).await?;
        if let Some(title) = title {
            let bytes = title.as_bytes();
            tx.execute(
                "INSERT INTO session_metadata(session_id, revision, title, title_source) VALUES ($1, 1, $2, 'manual')",
                &[&session, &bytes],
            )
            .await
            .map_err(db_error)?;
        }
        if let Some(launch) = launch {
            agents::record_launch_key(&tx, session, launch).await?;
            tx.execute(
                "UPDATE session_launch_keys SET published=TRUE WHERE launch_id=$1 AND session_id=$2",
                &[&launch.launch_id, &session],
            )
            .await
            .map_err(db_error)?;
        }
        tx.commit().await.map_err(db_error)
    }

    pub(in crate::storage) async fn fork_session(
        &self,
        source: &str,
        dest: &str,
        at: u64,
        config: &str,
    ) -> Result<()> {
        let mut client = self.client().await?;
        let tx = client.transaction().await.map_err(db_error)?;
        begin_fork(self, &tx, source, dest, config).await?;
        fork_timeline(&tx, source, dest, at).await?;
        finish_fork(&tx, source, dest).await?;
        tx.commit().await.map_err(db_error)
    }

    pub(in crate::storage) async fn fork_branch_session(
        &self,
        source: &str,
        dest: &str,
        segments: &[(String, u64)],
        facts: &crate::storage::fork_chain::ForkFacts,
        config: &str,
    ) -> Result<()> {
        let mut client = self.client().await?;
        let tx = client.transaction().await.map_err(db_error)?;
        begin_fork(self, &tx, source, dest, config).await?;
        fork_branch_timeline(&tx, source, dest, segments, facts).await?;
        finish_fork(&tx, source, dest).await?;
        tx.commit().await.map_err(db_error)
    }

    pub(in crate::storage) async fn delete_owned_session(&self, id: &str) -> Result<bool> {
        let mut client = self.client().await?;
        let tx = client.transaction().await.map_err(db_error)?;
        let existed = delete_session(&tx, id, true).await?;
        tx.commit().await.map_err(db_error)?;
        Ok(existed)
    }

    pub(in crate::storage) async fn add_grant(
        &self,
        id: &str,
        path: &str,
        kind: &str,
        mode: &str,
    ) -> Result<()> {
        self.client()
            .await?
            .execute(
                "INSERT INTO session_grants(session_id, path, kind, mode) VALUES ($1,$2,$3,$4)
             ON CONFLICT(session_id, path, kind) DO UPDATE SET
             mode=CASE WHEN session_grants.mode='write' THEN 'write' ELSE excluded.mode END",
                &[&id, &path, &kind, &mode],
            )
            .await
            .map_err(db_error)?;
        Ok(())
    }

    pub(in crate::storage) async fn remove_grant(&self, id: &str, path: &str) -> Result<()> {
        self.client()
            .await?
            .execute(
                "DELETE FROM session_grants WHERE session_id=$1 AND path=$2",
                &[&id, &path],
            )
            .await
            .map_err(db_error)?;
        Ok(())
    }

    pub(in crate::storage) async fn grants(&self, id: &str) -> Result<Vec<SessionGrant>> {
        Ok(self
            .client()
            .await?
            .query(
                "SELECT path,kind,mode FROM session_grants WHERE session_id=$1 ORDER BY path,kind",
                &[&id],
            )
            .await
            .map_err(db_error)?
            .into_iter()
            .map(|r| SessionGrant {
                path: PathBuf::from(r.get::<_, String>(0)),
                kind: if r.get::<_, &str>(1) == "file" {
                    GrantKind::File
                } else {
                    GrantKind::Dir
                },
                mode: if r.get::<_, &str>(2) == "write" {
                    GrantMode::Write
                } else {
                    GrantMode::Read
                },
            })
            .collect())
    }

    pub(in crate::storage) async fn add_workspace_grant(
        &self,
        workspace_root: &str,
        path: &str,
        kind: &str,
        mode: &str,
    ) -> Result<()> {
        let now = now_ms()?;
        self.client()
            .await?
            .execute(
                "INSERT INTO workspace_grants(workspace_root, path, kind, mode, created_at_ms) VALUES ($1,$2,$3,$4,$5)
             ON CONFLICT(workspace_root, path, kind) DO UPDATE SET
             mode=CASE WHEN workspace_grants.mode='write' THEN 'write' ELSE excluded.mode END",
                &[&workspace_root, &path, &kind, &mode, &now],
            )
            .await
            .map_err(db_error)?;
        Ok(())
    }

    pub(in crate::storage) async fn remove_workspace_grant(
        &self,
        workspace_root: &str,
        path: &str,
    ) -> Result<()> {
        self.client()
            .await?
            .execute(
                "DELETE FROM workspace_grants WHERE workspace_root=$1 AND path=$2",
                &[&workspace_root, &path],
            )
            .await
            .map_err(db_error)?;
        Ok(())
    }

    pub(in crate::storage) async fn workspace_grants(
        &self,
        workspace_root: Option<&str>,
    ) -> Result<Vec<WorkspaceGrant>> {
        let client = self.client().await?;
        let rows = match workspace_root {
            Some(root) => client
                .query(
                    "SELECT workspace_root,path,kind,mode FROM workspace_grants WHERE workspace_root=$1 ORDER BY workspace_root,path,kind",
                    &[&root],
                )
                .await
                .map_err(db_error)?,
            None => client
                .query(
                    "SELECT workspace_root,path,kind,mode FROM workspace_grants ORDER BY workspace_root,path,kind",
                    &[],
                )
                .await
                .map_err(db_error)?,
        };
        Ok(rows
            .into_iter()
            .map(|r| WorkspaceGrant {
                workspace_root: PathBuf::from(r.get::<_, String>(0)),
                path: PathBuf::from(r.get::<_, String>(1)),
                kind: if r.get::<_, &str>(2) == "file" {
                    GrantKind::File
                } else {
                    GrantKind::Dir
                },
                mode: if r.get::<_, &str>(3) == "write" {
                    GrantMode::Write
                } else {
                    GrantMode::Read
                },
            })
            .collect())
    }

    pub(in crate::storage) async fn all_write_grant_paths(&self) -> Result<Vec<PathBuf>> {
        let rows = self
            .client()
            .await?
            .query(
                "SELECT path FROM workspace_grants WHERE mode='write'
                 UNION
                 SELECT path FROM session_grants WHERE mode='write'",
                &[],
            )
            .await
            .map_err(db_error)?;
        Ok(rows
            .into_iter()
            .map(|r| PathBuf::from(r.get::<_, String>(0)))
            .collect())
    }

    pub(in crate::storage) async fn set_config_field(
        &self,
        id: &str,
        field: &str,
        value: Option<&str>,
    ) -> Result<()> {
        let json_value = value.map(|text| serde_json::Value::String(text.to_owned()));
        self.set_config_json(id, field, json_value.as_ref()).await
    }

    pub(in crate::storage) async fn set_environment_record(
        &self,
        id: &str,
        environments: Option<&serde_json::Value>,
        on_demand: Option<&serde_json::Value>,
        keep_listed_marks: bool,
        mark_target: Option<&str>,
    ) -> Result<()> {
        let mut client = self.client().await?;
        let tx = client.transaction().await.map_err(db_error)?;
        let row = tx
            .query_opt(
                "SELECT config FROM agent_sessions WHERE session_id=$1 FOR UPDATE",
                &[&id],
            )
            .await
            .map_err(db_error)?
            .ok_or_else(|| AgentError::Closed(id.into()))?;
        let mut members: std::collections::BTreeMap<String, Box<serde_json::value::RawValue>> =
            serde_json::from_str(row.get(0)).map_err(|err| AgentError::Storage(err.to_string()))?;
        let on_demand: Option<serde_json::Value> = match mark_target {
            Some(target) => crate::storage::timeline::retained_on_demand_envs_for_target(
                row.get(0),
                environments,
                target,
            )?,
            None if keep_listed_marks => {
                crate::storage::timeline::retained_on_demand_envs(row.get(0), environments)?
            }
            None => on_demand.cloned(),
        };
        let on_demand = on_demand.as_ref();
        for (field, value) in [("environments", environments), ("onDemandEnvs", on_demand)] {
            match value {
                Some(value) => {
                    members.insert(
                        field.to_owned(),
                        serde_json::value::to_raw_value(value)
                            .map_err(|err| AgentError::Storage(err.to_string()))?,
                    );
                }
                None => {
                    members.remove(field);
                }
            }
        }
        let wire =
            serde_json::to_string(&members).map_err(|err| AgentError::Storage(err.to_string()))?;
        tx.execute(
            "UPDATE agent_sessions SET config=$2 WHERE session_id=$1",
            &[&id, &wire],
        )
        .await
        .map_err(db_error)?;
        tx.commit().await.map_err(db_error)
    }

    pub(in crate::storage) async fn set_config_json(
        &self,
        id: &str,
        field: &str,
        value: Option<&serde_json::Value>,
    ) -> Result<()> {
        let mut client = self.client().await?;
        let tx = client.transaction().await.map_err(db_error)?;
        let row = tx
            .query_opt(
                "SELECT config FROM agent_sessions WHERE session_id=$1 FOR UPDATE",
                &[&id],
            )
            .await
            .map_err(db_error)?
            .ok_or_else(|| AgentError::Closed(id.into()))?;
        let mut members: std::collections::BTreeMap<String, Box<serde_json::value::RawValue>> =
            serde_json::from_str(row.get(0)).map_err(|err| AgentError::Storage(err.to_string()))?;
        match value {
            Some(value) => {
                members.insert(
                    field.to_owned(),
                    serde_json::value::to_raw_value(value)
                        .map_err(|err| AgentError::Storage(err.to_string()))?,
                );
            }
            None => {
                members.remove(field);
            }
        }
        let wire =
            serde_json::to_string(&members).map_err(|err| AgentError::Storage(err.to_string()))?;
        tx.execute(
            "UPDATE agent_sessions SET config=$2 WHERE session_id=$1",
            &[&id, &wire],
        )
        .await
        .map_err(db_error)?;
        tx.commit().await.map_err(db_error)
    }

    pub(in crate::storage) async fn creation_record(
        &self,
        id: &str,
    ) -> Result<(SessionOrigin, Option<String>)> {
        let row = self
            .client()
            .await?
            .query_opt(
                "SELECT origin,leader_session_id FROM agent_sessions WHERE session_id=$1",
                &[&id],
            )
            .await
            .map_err(db_error)?
            .ok_or_else(|| AgentError::Closed(id.into()))?;
        let origin = crate::storage::timeline::origin_from_stored(row.get(0))?;
        Ok((origin, row.get(1)))
    }

    pub(in crate::storage) async fn session_protocol_version(
        &self,
        id: &str,
    ) -> Result<Option<u32>> {
        let row = self
            .client()
            .await?
            .query_opt(
                "SELECT protocol_version FROM session_owners WHERE session_id=$1",
                &[&id],
            )
            .await
            .map_err(db_error)?;
        row.map(|row| {
            u32::try_from(row.get::<_, i32>(0))
                .map_err(|_| AgentError::Storage("invalid session protocol version".into()))
        })
        .transpose()
    }

    pub(in crate::storage) async fn archived_at(&self, id: &str) -> Result<Option<u64>> {
        let row = self
            .client()
            .await?
            .query_opt(
                "SELECT archived_at_ms FROM agent_sessions WHERE session_id=$1",
                &[&id],
            )
            .await
            .map_err(db_error)?;
        match row.and_then(|row| row.get::<_, Option<i64>>(0)) {
            Some(value) if value >= 0 => Ok(Some(value as u64)),
            Some(_) => Err(AgentError::Storage("negative archived timestamp".into())),
            None => Ok(None),
        }
    }

    pub(in crate::storage) async fn archive_session(
        &self,
        id: &str,
        now_ms: u64,
    ) -> Result<crate::storage::ArchiveStoreOutcome> {
        let now = i64::try_from(now_ms)
            .map_err(|_| AgentError::InvalidInput("archive timestamp overflow".into()))?;
        let mut client = self.client().await?;
        let tx = client.transaction().await.map_err(db_error)?;
        let Some(row) = tx
            .query_opt(
                "SELECT archived_at_ms, is_member FROM agent_sessions WHERE session_id=$1 FOR UPDATE",
                &[&id],
            )
            .await
            .map_err(db_error)?
        else {
            tx.commit().await.map_err(db_error)?;
            return Ok(crate::storage::ArchiveStoreOutcome::NotFound);
        };
        if row.get::<_, bool>(1) {
            tx.commit().await.map_err(db_error)?;
            return Ok(crate::storage::ArchiveStoreOutcome::MemberRefused);
        }
        if let Some(existing) = row.get::<_, Option<i64>>(0) {
            if existing < 0 {
                return Err(AgentError::Storage("negative archived timestamp".into()));
            }
            tx.commit().await.map_err(db_error)?;
            return Ok(crate::storage::ArchiveStoreOutcome::Archived {
                archived_at: existing as u64,
                changed: false,
            });
        }
        tx.execute(
            "UPDATE agent_sessions SET archived_at_ms=$2 WHERE session_id=$1",
            &[&id, &now],
        )
        .await
        .map_err(db_error)?;
        tx.commit().await.map_err(db_error)?;
        Ok(crate::storage::ArchiveStoreOutcome::Archived {
            archived_at: now_ms,
            changed: true,
        })
    }

    pub(in crate::storage) async fn unarchive_session(
        &self,
        id: &str,
    ) -> Result<crate::storage::UnarchiveStoreOutcome> {
        let mut client = self.client().await?;
        let tx = client.transaction().await.map_err(db_error)?;
        let Some(row) = tx
            .query_opt(
                "SELECT archived_at_ms, is_member FROM agent_sessions WHERE session_id=$1 FOR UPDATE",
                &[&id],
            )
            .await
            .map_err(db_error)?
        else {
            tx.commit().await.map_err(db_error)?;
            return Ok(crate::storage::UnarchiveStoreOutcome::NotFound);
        };
        if row.get::<_, bool>(1) {
            tx.commit().await.map_err(db_error)?;
            return Ok(crate::storage::UnarchiveStoreOutcome::MemberRefused);
        }
        if row.get::<_, Option<i64>>(0).is_none() {
            tx.commit().await.map_err(db_error)?;
            return Ok(crate::storage::UnarchiveStoreOutcome::Unarchived { changed: false });
        }
        tx.execute(
            "UPDATE agent_sessions SET archived_at_ms=NULL WHERE session_id=$1",
            &[&id],
        )
        .await
        .map_err(db_error)?;
        tx.commit().await.map_err(db_error)?;
        Ok(crate::storage::UnarchiveStoreOutcome::Unarchived { changed: true })
    }

    pub(in crate::storage) async fn owner(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .client()
            .await?
            .query_opt(
                "SELECT agent_id FROM session_owners WHERE session_id=$1",
                &[&id],
            )
            .await
            .map_err(db_error)?
            .map(|r| r.get(0)))
    }

    pub(in crate::storage) async fn has_records(&self, id: &str) -> Result<bool> {
        Ok(self
            .client()
            .await?
            .query_opt("SELECT 1 FROM agent_sessions WHERE session_id=$1", &[&id])
            .await
            .map_err(db_error)?
            .is_some())
    }

    pub(in crate::storage) async fn session_config_text(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .client()
            .await?
            .query_opt(
                "SELECT config FROM agent_sessions WHERE session_id=$1",
                &[&id],
            )
            .await
            .map_err(db_error)?
            .map(|row| row.get(0)))
    }

    pub(in crate::storage) async fn associate_worktree(
        &self,
        session: &str,
        repository: &str,
        root: &str,
        subtree: &str,
        now: i64,
    ) -> Result<()> {
        let mut client = self.client().await?;
        let tx = client.transaction().await.map_err(db_error)?;
        tx.query_opt(
            "SELECT 1 FROM agent_sessions WHERE session_id=$1 FOR KEY SHARE",
            &[&session],
        )
        .await
        .map_err(db_error)?
        .ok_or_else(|| AgentError::Closed(session.into()))?;
        write_worktree(&tx, session, repository, root, subtree, None, now).await?;
        tx.commit().await.map_err(db_error)
    }

    pub(in crate::storage) async fn worktree_directories(
        &self,
    ) -> Result<Vec<WorktreeDirectoryRecord>> {
        let rows = self.client().await?.query(
            "SELECT repository, root, last_used_at_ms FROM worktree_directories ORDER BY repository, root",
            &[],
        ).await.map_err(db_error)?;
        Ok(rows
            .into_iter()
            .map(|r| WorktreeDirectoryRecord {
                directory: WorktreeDirectory {
                    repository: PathBuf::from(r.get::<_, String>(0)),
                    root: PathBuf::from(r.get::<_, String>(1)),
                },
                last_used_at_ms: r.get(2),
            })
            .collect())
    }

    pub(in crate::storage) async fn sessions_under_workspace(
        &self,
        root: &Path,
    ) -> Result<Vec<String>> {
        Ok(self
            .client()
            .await?
            .query(
                "SELECT session_id,cwd FROM session_catalog ORDER BY session_id",
                &[],
            )
            .await
            .map_err(db_error)?
            .into_iter()
            .filter(|r| Path::new(r.get::<_, &str>(1)).starts_with(root))
            .map(|r| r.get(0))
            .collect())
    }

    pub(in crate::storage) async fn worktree_usages(
        &self,
        repository: &str,
        root: &str,
    ) -> Result<Vec<WorktreeUsage>> {
        let rows = self
            .client()
            .await?
            .query(
                "SELECT session_id, subtree FROM session_worktrees
             WHERE repository=$1 AND root=$2 ORDER BY session_id",
                &[&repository, &root],
            )
            .await
            .map_err(db_error)?;
        Ok(rows
            .into_iter()
            .map(|r| WorktreeUsage {
                session_id: r.get(0),
                subtree: PathBuf::from(r.get::<_, String>(1)),
            })
            .collect())
    }

    pub(in crate::storage) async fn worktree_origins(
        &self,
        sessions: &[String],
        cancel: &CancellationToken,
    ) -> Result<Vec<WorktreeOrigin>> {
        let rows = self.query_cancellable(
            "SELECT session_id, repository, root, source_cwd FROM session_worktrees
             WHERE session_id=ANY($1) AND source_cwd IS NOT NULL ORDER BY session_id, repository, root",
            &[&sessions], cancel.clone(),
        ).await?;
        Ok(rows
            .into_iter()
            .map(|r| WorktreeOrigin {
                session_id: r.get(0),
                repository: PathBuf::from(r.get::<_, String>(1)),
                root: PathBuf::from(r.get::<_, String>(2)),
                source: PathBuf::from(r.get::<_, String>(3)),
            })
            .collect())
    }

    pub(in crate::storage) async fn remove_worktree_directory(
        &self,
        repository: &str,
        root: &str,
    ) -> Result<bool> {
        let mut client = self.client().await?;
        let tx = client.transaction().await.map_err(db_error)?;
        let row = tx
            .query_one(
                "SELECT EXISTS(SELECT 1 FROM session_worktrees WHERE repository=$1 AND root=$2)",
                &[&repository, &root],
            )
            .await
            .map_err(db_error)?;
        if row.get::<_, bool>(0) {
            return Err(AgentError::InvalidInput(
                "the worktree directory still has Session associations".into(),
            ));
        }
        let removed = tx
            .execute(
                "DELETE FROM worktree_directories WHERE repository=$1 AND root=$2",
                &[&repository, &root],
            )
            .await
            .map_err(db_error)?;
        tx.commit().await.map_err(db_error)?;
        Ok(removed > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ServerConfig,
        agents::AgentIndex,
        storage::{PreparedWorktree, SessionStore},
    };
    use dim_agent_capabilities::defaults;
    use dim_agent_runtime::{
        AgentBuilder, AgentConfig, CollaborationRole, ReplyLanguage, SessionEnvEntry,
        SessionEnvironmentsConfig, ToolMode,
    };

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires a disposable PostgreSQL database via DIM_TEST_POSTGRES_URL_FILE"]
    async fn postgres_owned_session_worktree_and_grants_survive_restart() {
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().canonicalize().unwrap();
        let url_file =
            std::env::var_os("DIM_TEST_POSTGRES_URL_FILE").expect("DIM_TEST_POSTGRES_URL_FILE");
        let local = directory.join("settings.sqlite");
        let serve = || {
            let mut builder = AgentBuilder::new(AgentConfig::default());
            defaults::install(&mut builder);
            defaults::mock_hosts(&mut builder);
            crate::serve(
                builder,
                ServerConfig {
                    database_path: Some(local.clone()),
                    session_postgres_url_file: Some(url_file.clone().into()),
                    ..Default::default()
                },
            )
        };
        let server = serve().await.unwrap();
        let store = server.service::<SessionStore>().unwrap();
        let agent = server
            .service::<AgentIndex>()
            .unwrap()
            .default_agent_id()
            .to_owned();
        let id = uuid::Uuid::new_v4().to_string();
        let fork = uuid::Uuid::new_v4().to_string();
        let worktree = WorktreeDirectory {
            repository: directory.join("repo.git"),
            root: directory.join("worktree"),
        };
        std::fs::create_dir_all(&worktree.root).unwrap();
        let prepared = PreparedWorktree {
            directory: worktree.clone(),
            subtree: worktree.root.clone(),
            source: directory.clone(),
        };
        let config = SessionConfig {
            cwd: worktree.root.to_str().unwrap().to_owned(),
            system_prompt: "preserve\0prompt".into(),
            ..Default::default()
        };
        let failure = store
            .create_owned_session_with_launch(
                &id,
                &config,
                &agent,
                4,
                None,
                SessionOrigin::Client,
                Some(prepared.clone()),
                Some(LaunchKeyInput {
                    launch_id: id.clone(),
                    fingerprint: id.clone(),
                    policy: "{}".into(),
                    worktree: None,
                    reserved_at_ms: 0,
                }),
            )
            .await;
        assert!(
            matches!(failure, Err(AgentError::Reloading(_))),
            "{failure:?}"
        );
        assert!(!store.has_records(&id).await.unwrap());
        assert!(store.owner(&id).await.unwrap().is_none());
        assert!(
            store
                .worktree_directories()
                .await
                .unwrap()
                .iter()
                .all(|r| r.directory != worktree)
        );
        store
            .create_owned_session(
                &id,
                &config,
                &agent,
                4,
                None,
                SessionOrigin::Automation,
                Some(prepared),
            )
            .await
            .unwrap();
        store
            .add_grant(&id, directory.clone(), GrantKind::Dir, GrantMode::Write)
            .await
            .unwrap();
        store
            .add_grant(&id, directory.clone(), GrantKind::Dir, GrantMode::Read)
            .await
            .unwrap();
        let member = uuid::Uuid::new_v4().to_string();
        let member_config = SessionConfig {
            collaboration_role: CollaborationRole::Member,
            ..config.clone()
        };
        store
            .create_owned_session(
                &member,
                &member_config,
                &agent,
                4,
                Some(id.clone()),
                SessionOrigin::Internal,
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            store.led_members(&id).await.unwrap(),
            std::slice::from_ref(&member)
        );
        assert!(store.delete_session(&member).await.unwrap());
        let (language, mode) = tokio::join!(
            store.set_session_language(&id, Some(ReplyLanguage::Japanese)),
            store.set_session_tool_mode(&id, ToolMode::Shell)
        );
        language.unwrap();
        mode.unwrap();
        let text = store.session_config_text(&id).await.unwrap().unwrap();
        store.fork_session(&id, &fork, 0, &text).await.unwrap();
        drop(store);
        server.shutdown();
        server.join().await.unwrap();
        {
            let db = rusqlite::Connection::open(&local).unwrap();
            let local_sessions: i64 = db
                .query_row("SELECT count(*) FROM agent_sessions", [], |r| r.get(0))
                .unwrap();
            assert_eq!(local_sessions, 0);
        }
        let server = serve().await.unwrap();
        let store = server.service::<SessionStore>().unwrap();
        assert_eq!(store.owner(&fork).await.unwrap().as_ref(), Some(&agent));
        assert_eq!(
            store.creation_record(&id).await.unwrap(),
            (SessionOrigin::Automation, None)
        );
        assert_eq!(
            store.creation_record(&fork).await.unwrap(),
            (SessionOrigin::Client, None)
        );
        assert_eq!(
            store.session_config_text(&fork).await.unwrap().as_ref(),
            Some(&text)
        );
        let restored: SessionConfig = serde_json::from_str(&text).unwrap();
        assert_eq!(restored.language, Some(ReplyLanguage::Japanese));
        assert_eq!(restored.tool_mode, ToolMode::Shell);
        assert_eq!(restored.system_prompt, config.system_prompt);
        assert_eq!(
            store.grants(&id).await.unwrap(),
            [SessionGrant {
                path: directory.clone(),
                kind: GrantKind::Dir,
                mode: GrantMode::Write
            }]
        );
        assert!(store.grants(&fork).await.unwrap().is_empty());
        assert_eq!(
            store.worktree_usages(worktree.clone()).await.unwrap(),
            [WorktreeUsage {
                session_id: id.clone(),
                subtree: worktree.root.clone()
            }]
        );
        assert_eq!(
            store
                .worktree_origins(
                    std::slice::from_ref(&id),
                    std::sync::Arc::new(|| Box::pin(std::future::pending()))
                )
                .await
                .unwrap()[0]
                .source,
            directory
        );
        store.remove_grant(&id, directory).await.unwrap();
        assert!(store.grants(&id).await.unwrap().is_empty());
        assert!(store.delete_session(&id).await.unwrap());
        assert!(store.delete_session(&fork).await.unwrap());
        assert!(store.remove_worktree_directory(worktree).await.unwrap());
        drop(store);
        server.shutdown();
        server.join().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires a disposable PostgreSQL database via DIM_TEST_POSTGRES_URL_FILE"]
    async fn postgres_environment_marks_write_once_and_survive_fork_and_restart() {
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().canonicalize().unwrap();
        let url_file =
            std::env::var_os("DIM_TEST_POSTGRES_URL_FILE").expect("DIM_TEST_POSTGRES_URL_FILE");
        let local = directory.join("settings.sqlite");
        let serve = || {
            let mut builder = AgentBuilder::new(AgentConfig::default());
            defaults::install(&mut builder);
            defaults::mock_hosts(&mut builder);
            crate::serve(
                builder,
                ServerConfig {
                    database_path: Some(local.clone()),
                    session_postgres_url_file: Some(url_file.clone().into()),
                    ..Default::default()
                },
            )
        };
        let server = serve().await.unwrap();
        let store = server.service::<SessionStore>().unwrap();
        let agent = server
            .service::<AgentIndex>()
            .unwrap()
            .default_agent_id()
            .to_owned();
        let id = uuid::Uuid::new_v4().to_string();
        let fork = uuid::Uuid::new_v4().to_string();
        let (a, b, c) = (
            directory.join("a"),
            directory.join("b"),
            directory.join("c"),
        );
        for root in [&a, &b, &c] {
            std::fs::create_dir_all(root).unwrap();
        }
        let mut envs = std::collections::BTreeMap::new();
        envs.insert(
            "worker-a".to_owned(),
            SessionEnvEntry {
                cwd: a.to_string_lossy().into_owned(),
            },
        );
        envs.insert(
            "worker-b".to_owned(),
            SessionEnvEntry {
                cwd: b.to_string_lossy().into_owned(),
            },
        );
        let config = SessionConfig {
            cwd: a.to_string_lossy().into_owned(),
            environments: Some(SessionEnvironmentsConfig {
                envs: envs.clone(),
                default_env: "worker-a".to_owned(),
            }),
            on_demand_envs: ["worker-a".to_owned()].into(),
            ..Default::default()
        };
        store
            .create_owned_session(&id, &config, &agent, 4, None, SessionOrigin::Client, None)
            .await
            .unwrap();

        let mut changed = envs;
        changed.insert(
            "worker-c".to_owned(),
            SessionEnvEntry {
                cwd: c.to_string_lossy().into_owned(),
            },
        );
        store
            .set_session_environments(
                &id,
                Some(SessionEnvironmentsConfig {
                    envs: changed.clone(),
                    default_env: "worker-c".to_owned(),
                }),
                Some(["worker-b".to_owned()].into()),
            )
            .await
            .unwrap();
        let mut invalid = changed.clone();
        invalid.insert(
            "local".to_owned(),
            SessionEnvEntry {
                cwd: directory.to_string_lossy().into_owned(),
            },
        );
        store
            .set_session_environments(
                &id,
                Some(SessionEnvironmentsConfig {
                    envs: invalid,
                    default_env: "local".to_owned(),
                }),
                Some(["local".to_owned()].into()),
            )
            .await
            .unwrap();
        let accepted: SessionConfig =
            serde_json::from_str(&store.session_config_text(&id).await.unwrap().unwrap()).unwrap();
        assert_eq!(accepted.on_demand_envs, ["local".to_owned()].into());
        store
            .set_session_environments(&id, None, Some(["local".to_owned()].into()))
            .await
            .unwrap();
        let cleared_text = store.session_config_text(&id).await.unwrap().unwrap();
        let cleared_raw: serde_json::Value = serde_json::from_str(&cleared_text).unwrap();
        assert!(cleared_raw.get("environments").is_none(), "{cleared_raw}");
        assert!(cleared_raw.get("onDemandEnvs").is_none(), "{cleared_raw}");
        let cleared: SessionConfig = serde_json::from_str(&cleared_text).unwrap();
        assert!(cleared.environments.is_none());
        assert!(cleared.on_demand_envs.is_empty());
        store
            .set_session_environments(
                &id,
                Some(SessionEnvironmentsConfig {
                    envs: changed.clone(),
                    default_env: "worker-c".to_owned(),
                }),
                None,
            )
            .await
            .unwrap();
        let readded: SessionConfig =
            serde_json::from_str(&store.session_config_text(&id).await.unwrap().unwrap()).unwrap();
        assert!(readded.environments.is_some());
        assert!(readded.on_demand_envs.is_empty());
        store
            .set_session_environments(
                &id,
                Some(SessionEnvironmentsConfig {
                    envs: changed.clone(),
                    default_env: "worker-c".to_owned(),
                }),
                Some(["worker-b".to_owned()].into()),
            )
            .await
            .unwrap();
        store
            .mark_session_environment_on_demand(
                &id,
                &SessionEnvironmentsConfig {
                    envs: changed.clone(),
                    default_env: "worker-c".to_owned(),
                },
                "worker-c",
            )
            .await
            .unwrap();
        let marked: SessionConfig =
            serde_json::from_str(&store.session_config_text(&id).await.unwrap().unwrap()).unwrap();
        assert_eq!(
            marked.on_demand_envs,
            ["worker-b".to_owned(), "worker-c".to_owned()].into()
        );
        store
            .set_session_environments(
                &id,
                Some(SessionEnvironmentsConfig {
                    envs: changed.clone(),
                    default_env: "worker-c".to_owned(),
                }),
                Some(["worker-b".to_owned()].into()),
            )
            .await
            .unwrap();

        let text = store.session_config_text(&id).await.unwrap().unwrap();
        let stored: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(stored["onDemandEnvs"], serde_json::json!(["worker-b"]));
        assert_eq!(stored["environments"]["defaultEnv"], "worker-c");
        assert!(
            stored["environments"]
                .as_object()
                .is_some_and(|environments| !environments.contains_key("onDemandEnvs")),
            "{stored}"
        );
        store.fork_session(&id, &fork, 0, &text).await.unwrap();
        let forked_text = store.session_config_text(&fork).await.unwrap().unwrap();
        let forked: SessionConfig = serde_json::from_str(&forked_text).unwrap();
        assert_eq!(forked.on_demand_envs, ["worker-b".to_owned()].into());
        assert_eq!(forked.environments.unwrap().envs, changed);

        drop(store);
        server.shutdown();
        server.join().await.unwrap();

        let server = serve().await.unwrap();
        let store = server.service::<SessionStore>().unwrap();
        let restarted_text = store.session_config_text(&id).await.unwrap().unwrap();
        let restarted: SessionConfig = serde_json::from_str(&restarted_text).unwrap();
        assert_eq!(restarted.on_demand_envs, ["worker-b".to_owned()].into());
        let environments = restarted.environments.expect("environments restored");
        assert_eq!(environments.envs, changed);
        assert_eq!(environments.default_env, "worker-c");
        assert!(store.delete_session(&id).await.unwrap());
        assert!(store.delete_session(&fork).await.unwrap());
        drop(store);
        server.shutdown();
        server.join().await.unwrap();
    }

    #[tokio::test]
    async fn postgres_archive_and_unarchive_wire_parity() {
        use crate::storage::{ArchiveStoreOutcome, UnarchiveStoreOutcome};
        use deadpool_postgres::{Manager, Pool};
        use std::collections::HashMap;
        use std::sync::{Mutex, OnceLock};
        use std::time::Duration;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        use tokio_postgres::config::SslMode;
        use tokio_postgres_rustls::MakeRustlsConnect;

        fn frame(tag: u8, payload: &[u8]) -> Vec<u8> {
            let mut out = Vec::with_capacity(5 + payload.len());
            out.push(tag);
            out.extend_from_slice(&((payload.len() + 4) as u32).to_be_bytes());
            out.extend_from_slice(payload);
            out
        }

        fn row_description(columns: &[(&str, i32, i16)]) -> Vec<u8> {
            let mut body = Vec::new();
            body.extend_from_slice(&(columns.len() as i16).to_be_bytes());
            for (name, oid, size) in columns {
                body.extend_from_slice(name.as_bytes());
                body.push(0);
                body.extend_from_slice(&0i32.to_be_bytes());
                body.extend_from_slice(&0i16.to_be_bytes());
                body.extend_from_slice(&oid.to_be_bytes());
                body.extend_from_slice(&size.to_be_bytes());
                body.extend_from_slice(&(-1i32).to_be_bytes());
                body.extend_from_slice(&1i16.to_be_bytes());
            }
            frame(b'T', &body)
        }

        fn data_row(values: &[Option<&[u8]>]) -> Vec<u8> {
            let mut body = Vec::new();
            body.extend_from_slice(&(values.len() as i16).to_be_bytes());
            for value in values {
                match value {
                    Some(bytes) => {
                        body.extend_from_slice(&(bytes.len() as i32).to_be_bytes());
                        body.extend_from_slice(bytes);
                    }
                    None => body.extend_from_slice(&(-1i32).to_be_bytes()),
                }
            }
            frame(b'D', &body)
        }

        fn parse_bind(body: &[u8]) -> (String, Vec<Vec<u8>>) {
            let mut cursor = 0;
            while cursor < body.len() && body[cursor] != 0 {
                cursor += 1;
            }
            cursor += 1;
            let stmt_start = cursor;
            while cursor < body.len() && body[cursor] != 0 {
                cursor += 1;
            }
            let stmt = std::str::from_utf8(&body[stmt_start..cursor])
                .unwrap_or("")
                .to_owned();
            cursor += 1;
            let format_count = u16::from_be_bytes([body[cursor], body[cursor + 1]]) as usize;
            cursor += 2 + format_count * 2;
            let param_count = u16::from_be_bytes([body[cursor], body[cursor + 1]]) as usize;
            cursor += 2;
            let mut params = Vec::with_capacity(param_count);
            for _ in 0..param_count {
                let len = i32::from_be_bytes([
                    body[cursor],
                    body[cursor + 1],
                    body[cursor + 2],
                    body[cursor + 3],
                ]) as usize;
                cursor += 4;
                params.push(body[cursor..cursor + len].to_vec());
                cursor += len;
            }
            (stmt, params)
        }

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let captured_sql = Arc::new(Mutex::new(Vec::<String>::new()));
        let sql_log = captured_sql.clone();

        let server = tokio::spawn(async move {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let mut hdr = [0u8; 8];
            if socket.read_exact(&mut hdr).await.is_err() {
                return;
            }
            let startup_len = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
            let mut rest = vec![0u8; startup_len.saturating_sub(8)];
            if socket.read_exact(&mut rest).await.is_err() {
                return;
            }
            let mut boot = Vec::new();
            boot.extend_from_slice(&frame(b'R', &0i32.to_be_bytes()));
            boot.extend_from_slice(&frame(b'Z', b"I"));
            if socket.write_all(&boot).await.is_err() {
                return;
            }

            let mut state: HashMap<String, (Option<i64>, bool)> = HashMap::from([
                ("s-open".to_owned(), (None, false)),
                ("s-archived".to_owned(), (Some(1_700_000_000_000), false)),
                ("s-member".to_owned(), (None, true)),
            ]);
            let mut statements: HashMap<String, String> = HashMap::new();
            let mut active_sql = String::new();
            let mut in_tx = false;

            loop {
                let mut msg_hdr = [0u8; 5];
                if socket.read_exact(&mut msg_hdr).await.is_err() {
                    break;
                }
                let tag = msg_hdr[0];
                let len =
                    u32::from_be_bytes([msg_hdr[1], msg_hdr[2], msg_hdr[3], msg_hdr[4]]) as usize;
                let mut body = vec![0u8; len.saturating_sub(4)];
                if socket.read_exact(&mut body).await.is_err() {
                    break;
                }
                match tag {
                    b'Q' => {
                        let query = std::str::from_utf8(&body)
                            .unwrap_or("")
                            .trim_end_matches('\0');
                        if query.starts_with("BEGIN") {
                            in_tx = true;
                        } else if query.starts_with("COMMIT") || query.starts_with("ROLLBACK") {
                            in_tx = false;
                        }
                        let mut out = Vec::new();
                        out.extend_from_slice(&frame(b'C', b"OK\0"));
                        out.extend_from_slice(&frame(b'Z', &[if in_tx { b'T' } else { b'I' }]));
                        if socket.write_all(&out).await.is_err() {
                            break;
                        }
                    }
                    b'P' => {
                        let mut parts = body.split(|&b| b == 0);
                        let stmt = std::str::from_utf8(parts.next().unwrap_or(&[]))
                            .unwrap_or("")
                            .to_owned();
                        let sql = std::str::from_utf8(parts.next().unwrap_or(&[]))
                            .unwrap_or("")
                            .to_owned();
                        sql_log.lock().unwrap().push(sql.clone());
                        active_sql = sql.clone();
                        statements.insert(stmt, sql);
                        if socket.write_all(&frame(b'1', &[])).await.is_err() {
                            break;
                        }
                    }
                    b'D' => {
                        let stmt = std::str::from_utf8(&body[1..])
                            .unwrap_or("")
                            .trim_end_matches('\0');
                        let sql = statements
                            .get(stmt)
                            .map(String::as_str)
                            .unwrap_or(&active_sql);
                        let mut out = Vec::new();
                        if sql.starts_with("SELECT archived_at_ms, is_member") {
                            out.extend_from_slice(&frame(
                                b't',
                                &[&1i16.to_be_bytes()[..], &25i32.to_be_bytes()[..]].concat(),
                            ));
                            out.extend_from_slice(&row_description(&[
                                ("archived_at_ms", 20, 8),
                                ("is_member", 16, 1),
                            ]));
                        } else if sql.starts_with("SELECT protocol_version FROM session_owners") {
                            out.extend_from_slice(&frame(
                                b't',
                                &[&1i16.to_be_bytes()[..], &25i32.to_be_bytes()[..]].concat(),
                            ));
                            out.extend_from_slice(&row_description(&[("protocol_version", 23, 4)]));
                        } else if sql.starts_with("SELECT archived_at_ms FROM") {
                            out.extend_from_slice(&frame(
                                b't',
                                &[&1i16.to_be_bytes()[..], &25i32.to_be_bytes()[..]].concat(),
                            ));
                            out.extend_from_slice(&row_description(&[("archived_at_ms", 20, 8)]));
                        } else if sql.starts_with("UPDATE agent_sessions SET archived_at_ms=$2") {
                            out.extend_from_slice(&frame(
                                b't',
                                &[
                                    &2i16.to_be_bytes()[..],
                                    &25i32.to_be_bytes()[..],
                                    &20i32.to_be_bytes()[..],
                                ]
                                .concat(),
                            ));
                            out.extend_from_slice(&frame(b'n', &[]));
                        } else {
                            out.extend_from_slice(&frame(
                                b't',
                                &[&1i16.to_be_bytes()[..], &25i32.to_be_bytes()[..]].concat(),
                            ));
                            out.extend_from_slice(&frame(b'n', &[]));
                        }
                        if socket.write_all(&out).await.is_err() {
                            break;
                        }
                    }
                    b'B' => {
                        let (stmt, params) = parse_bind(&body);
                        let sql = statements
                            .get(&stmt)
                            .map(String::as_str)
                            .unwrap_or(&active_sql);
                        let id = params
                            .first()
                            .and_then(|bytes| std::str::from_utf8(bytes).ok())
                            .unwrap_or("");
                        let mut out = Vec::new();
                        out.extend_from_slice(&frame(b'2', &[]));
                        if sql.starts_with("SELECT archived_at_ms, is_member") {
                            if let Some((archived, is_member)) = state.get(id).copied() {
                                let ts = archived.map(i64::to_be_bytes);
                                let member = [u8::from(is_member)];
                                out.extend_from_slice(&data_row(&[
                                    ts.as_ref().map(|b| &b[..]),
                                    Some(&member[..]),
                                ]));
                                out.extend_from_slice(&frame(b'C', b"SELECT 1\0"));
                            } else {
                                out.extend_from_slice(&frame(b'C', b"SELECT 0\0"));
                            }
                        } else if sql.starts_with("SELECT protocol_version FROM session_owners") {
                            if state.contains_key(id) {
                                let version = 4i32.to_be_bytes();
                                out.extend_from_slice(&data_row(&[Some(&version[..])]));
                                out.extend_from_slice(&frame(b'C', b"SELECT 1\0"));
                            } else {
                                out.extend_from_slice(&frame(b'C', b"SELECT 0\0"));
                            }
                        } else if sql.starts_with("SELECT archived_at_ms FROM") {
                            if let Some((archived, _)) = state.get(id).copied() {
                                let ts = archived.map(i64::to_be_bytes);
                                out.extend_from_slice(&data_row(&[ts.as_ref().map(|b| &b[..])]));
                                out.extend_from_slice(&frame(b'C', b"SELECT 1\0"));
                            } else {
                                out.extend_from_slice(&frame(b'C', b"SELECT 0\0"));
                            }
                        } else if sql.starts_with("UPDATE agent_sessions SET archived_at_ms=$2") {
                            let ts = i64::from_be_bytes(params[1].as_slice().try_into().unwrap());
                            if let Some(entry) = state.get_mut(id) {
                                entry.0 = Some(ts);
                            }
                            out.extend_from_slice(&frame(b'C', b"UPDATE 1\0"));
                        } else if sql.starts_with("UPDATE agent_sessions SET archived_at_ms=NULL") {
                            if let Some(entry) = state.get_mut(id) {
                                entry.0 = None;
                            }
                            out.extend_from_slice(&frame(b'C', b"UPDATE 1\0"));
                        } else {
                            out.extend_from_slice(&frame(b'C', b"OK\0"));
                        }
                        if socket.write_all(&out).await.is_err() {
                            break;
                        }
                    }
                    b'S' => {
                        let out = frame(b'Z', &[if in_tx { b'T' } else { b'I' }]);
                        if socket.write_all(&out).await.is_err() {
                            break;
                        }
                    }
                    b'X' => break,
                    _ => {}
                }
            }
        });

        let mut config = tokio_postgres::Config::new();
        config
            .host("127.0.0.1")
            .port(port)
            .user("dim")
            .dbname("dim")
            .ssl_mode(SslMode::Disable);
        let tls = MakeRustlsConnect::new(
            rustls::ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(rustls::RootCertStore::empty())
            .with_no_client_auth(),
        );
        let pool = Pool::builder(Manager::new(config, tls.clone()))
            .build()
            .unwrap();
        let storage = PostgresStorage {
            pool,
            tls,
            store_id: "test-store".into(),
            initialized: OnceLock::new(),
            round_trip: Duration::from_millis(1),
            output_root: OnceLock::new(),
            launch_flights: Default::default(),
        };

        assert_eq!(
            storage.session_protocol_version("s-open").await.unwrap(),
            Some(4)
        );
        assert_eq!(
            storage.session_protocol_version("missing").await.unwrap(),
            None
        );
        assert_eq!(storage.archived_at("s-open").await.unwrap(), None);
        assert_eq!(
            storage.archived_at("s-archived").await.unwrap(),
            Some(1_700_000_000_000)
        );
        assert_eq!(
            storage
                .archive_session("s-open", 1_800_000_000_000)
                .await
                .unwrap(),
            ArchiveStoreOutcome::Archived {
                archived_at: 1_800_000_000_000,
                changed: true,
            }
        );
        assert_eq!(
            storage
                .archive_session("s-open", 1_900_000_000_000)
                .await
                .unwrap(),
            ArchiveStoreOutcome::Archived {
                archived_at: 1_800_000_000_000,
                changed: false,
            }
        );
        assert_eq!(
            storage
                .archive_session("s-member", 1_800_000_000_000)
                .await
                .unwrap(),
            ArchiveStoreOutcome::MemberRefused
        );
        assert_eq!(
            storage
                .archive_session("missing", 1_800_000_000_000)
                .await
                .unwrap(),
            ArchiveStoreOutcome::NotFound
        );
        assert_eq!(
            storage.unarchive_session("s-open").await.unwrap(),
            UnarchiveStoreOutcome::Unarchived { changed: true }
        );
        assert_eq!(
            storage.unarchive_session("s-open").await.unwrap(),
            UnarchiveStoreOutcome::Unarchived { changed: false }
        );
        assert_eq!(
            storage.unarchive_session("s-member").await.unwrap(),
            UnarchiveStoreOutcome::MemberRefused
        );
        assert_eq!(
            storage.unarchive_session("missing").await.unwrap(),
            UnarchiveStoreOutcome::NotFound
        );

        let sql = captured_sql.lock().unwrap().clone();
        assert!(
            sql.iter()
                .any(|query| query
                    == "UPDATE agent_sessions SET archived_at_ms=$2 WHERE session_id=$1"),
            "{sql:?}"
        );
        assert!(
            sql.iter().any(|query| query
                == "UPDATE agent_sessions SET archived_at_ms=NULL WHERE session_id=$1"),
            "{sql:?}"
        );

        server.abort();
    }
}
