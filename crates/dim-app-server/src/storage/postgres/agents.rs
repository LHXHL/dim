//! The Agent directory, Session ownership and durable `sessions.launch` mappings.
use super::{PostgresStorage, db_error};
use crate::{
    agent_records::{AgentRecord, SessionOwner, UnfinishedOwned},
    protocol::PROTOCOL_VERSION,
    storage::{LaunchKeyInput, LaunchKeyRecord, SessionStore, timeline::SessionBackend},
};
use dim_agent_runtime::{AgentError, Result};
use dim_agent_types::AgentProfile;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio_postgres::{Row, Transaction};

impl SessionStore {
    pub(crate) async fn agents(&self) -> Result<Vec<AgentRecord>> {
        let db = match &self.backend {
            SessionBackend::Sqlite(store) => return store.db.agents().await,
            SessionBackend::Postgres(store) => &store.db,
        };
        let rows = db
            .client()
            .await?
            .query(
                "SELECT agent_id, profile, is_default, owner_session_id
             FROM agents ORDER BY is_default DESC, agent_id",
                &[],
            )
            .await
            .map_err(db_error)?;
        let agents: Vec<_> = rows
            .iter()
            .map(|row| AgentRecord {
                id: row.get(0),
                profile: serde_json::from_str(row.get(1)).map_err(|error| error.to_string()),
                default: row.get(2),
                owner: row.get(3),
            })
            .collect();
        if !agents.is_empty() && agents.iter().filter(|agent| agent.default).count() != 1 {
            return Err(AgentError::Storage(
                "Agent directory has no unique default Agent".into(),
            ));
        }
        Ok(agents)
    }

    pub(crate) async fn save(
        &self,
        id: &str,
        profile: &AgentProfile,
        default: bool,
        owner: Option<&str>,
    ) -> Result<()> {
        let db = match &self.backend {
            SessionBackend::Sqlite(store) => {
                return store.db.save(id, profile, default, owner).await;
            }
            SessionBackend::Postgres(store) => &store.db,
        };
        let text = serde_json::to_string(profile)
            .map_err(|error| AgentError::Storage(error.to_string()))?;
        let mut client = db.client().await?;
        let tx = client.transaction().await.map_err(db_error)?;
        let inserted = tx
            .execute(
                "INSERT INTO agents (agent_id, profile, is_default, owner_session_id)
             VALUES ($1, $2, $3, $4) ON CONFLICT (agent_id) DO NOTHING",
                &[&id, &text, &default, &owner],
            )
            .await
            .map_err(db_error)?;
        if inserted == 0 {
            let row = tx
                .query_one(
                    "SELECT profile, is_default, owner_session_id FROM agents
                 WHERE agent_id=$1 FOR UPDATE",
                    &[&id],
                )
                .await
                .map_err(db_error)?;
            let stored: AgentProfile = serde_json::from_str(row.get(0))
                .map_err(|error| AgentError::Storage(format!("agent {id}: {error}")))?;
            if row.get::<_, bool>(1) != default
                || row.get::<_, Option<&str>>(2) != owner
                || (!default && &stored != profile)
            {
                return Err(AgentError::Storage(format!(
                    "agent {id} differs from its stored profile"
                )));
            }
            if &stored != profile {
                tx.execute(
                    "UPDATE agents SET profile=$2 WHERE agent_id=$1",
                    &[&id, &text],
                )
                .await
                .map_err(db_error)?;
            }
        }
        tx.commit().await.map_err(db_error)
    }

    pub(crate) async fn delete(&self, id: &str) -> Result<()> {
        match &self.backend {
            SessionBackend::Sqlite(store) => store.db.delete(id).await,
            SessionBackend::Postgres(store) => {
                store
                    .db
                    .client()
                    .await?
                    .execute("DELETE FROM agents WHERE agent_id=$1", &[&id])
                    .await
                    .map_err(db_error)?;
                Ok(())
            }
        }
    }

    pub(crate) async fn owned_agents(&self, owner: &str) -> Result<Vec<String>> {
        match &self.backend {
            SessionBackend::Sqlite(store) => store.db.owned_agents(owner).await,
            SessionBackend::Postgres(store) => {
                ids(
                    &store.db,
                    "SELECT agent_id FROM agents WHERE owner_session_id=$1 ORDER BY agent_id",
                    owner,
                )
                .await
            }
        }
    }

    pub(crate) async fn led_members(&self, leader: &str) -> Result<Vec<String>> {
        match &self.backend {
            SessionBackend::Sqlite(store) => store.db.led_members(leader).await,
            SessionBackend::Postgres(store) => {
                ids(
                    &store.db,
                    "SELECT session_id FROM agent_sessions
                 WHERE leader_session_id=$1 AND is_member ORDER BY session_id",
                    leader,
                )
                .await
            }
        }
    }

    pub(crate) async fn member_sessions(&self, agent: &str) -> Result<Vec<String>> {
        match &self.backend {
            SessionBackend::Sqlite(store) => store.db.member_sessions(agent).await,
            SessionBackend::Postgres(store) => {
                ids(
                    &store.db,
                    "SELECT session_id FROM session_owners WHERE agent_id=$1 ORDER BY session_id",
                    agent,
                )
                .await
            }
        }
    }

    pub(crate) async fn agent_owner(&self, agent: &str) -> Result<Option<String>> {
        let db = match &self.backend {
            SessionBackend::Sqlite(store) => return store.db.agent_owner(agent).await,
            SessionBackend::Postgres(store) => &store.db,
        };
        Ok(db
            .client()
            .await?
            .query_opt(
                "SELECT owner_session_id FROM agents WHERE agent_id=$1",
                &[&agent],
            )
            .await
            .map_err(db_error)?
            .and_then(|row| row.get(0)))
    }

    pub(crate) async fn members(&self) -> Result<Vec<(String, String)>> {
        let db = match &self.backend {
            SessionBackend::Sqlite(store) => return store.db.members().await,
            SessionBackend::Postgres(store) => &store.db,
        };
        let rows = db
            .client()
            .await?
            .query(
                "SELECT session_id, leader_session_id FROM agent_sessions
             WHERE leader_session_id IS NOT NULL AND is_member ORDER BY session_id",
                &[],
            )
            .await
            .map_err(db_error)?;
        Ok(rows.iter().map(|row| (row.get(0), row.get(1))).collect())
    }

    pub(crate) async fn unfinished_owned(&self) -> Result<UnfinishedOwned> {
        let db = match &self.backend {
            SessionBackend::Sqlite(store) => return store.db.unfinished_owned().await,
            SessionBackend::Postgres(store) => &store.db,
        };
        let rows = db
            .client()
            .await?
            .query(
                "SELECT a.agent_id, s.session_id IS NOT NULL FROM agents a
             LEFT JOIN agent_sessions s ON s.session_id=a.owner_session_id
             WHERE a.owner_session_id IS NOT NULL AND (s.session_id IS NULL OR NOT EXISTS
                 (SELECT 1 FROM session_owners o WHERE o.agent_id=a.agent_id)) ORDER BY a.agent_id",
                &[],
            )
            .await
            .map_err(db_error)?;
        let mut unfinished = UnfinishedOwned {
            incomplete: Vec::new(),
            orphaned: Vec::new(),
        };
        for row in rows {
            if row.get(1) {
                unfinished.incomplete.push(row.get(0));
            } else {
                unfinished.orphaned.push(row.get(0));
            }
        }
        Ok(unfinished)
    }

    pub(crate) async fn owners(&self) -> Result<Vec<SessionOwner>> {
        let db = match &self.backend {
            SessionBackend::Sqlite(store) => return store.db.owners().await,
            SessionBackend::Postgres(store) => &store.db,
        };
        // Ownership has foreign keys to both tables. A Timeline-only Session can lack an owner.
        let rows = db
            .client()
            .await?
            .query(
                "SELECT s.session_id, o.agent_id, o.protocol_version FROM agent_sessions s
             LEFT JOIN session_owners o USING (session_id) ORDER BY s.session_id",
                &[],
            )
            .await
            .map_err(db_error)?;
        Ok(rows
            .iter()
            .map(|row| {
                let agent: Option<String> = row.get(1);
                let version = row
                    .get::<_, Option<i32>>(2)
                    .and_then(|value| u32::try_from(value).ok())
                    .filter(|value| (1..=PROTOCOL_VERSION).contains(value));
                let error = if agent.is_none() {
                    Some("owning Agent is missing or invalid".into())
                } else if version.is_none() {
                    Some("protocol version is invalid or unsupported".into())
                } else {
                    None
                };
                SessionOwner {
                    session_id: row.get(0),
                    owner: agent.zip(version),
                    error,
                }
            })
            .collect())
    }

    pub(crate) fn launch_flights(&self) -> Arc<Mutex<HashMap<String, u64>>> {
        match &self.backend {
            SessionBackend::Sqlite(store) => store.db.launch_flights(),
            SessionBackend::Postgres(store) => store.db.launch_flights.clone(),
        }
    }

    pub(crate) async fn launch_key(&self, launch_id: String) -> Result<Option<LaunchKeyRecord>> {
        let db = match &self.backend {
            SessionBackend::Sqlite(store) => return store.db.launch_key(launch_id).await,
            SessionBackend::Postgres(store) => &store.db,
        };
        Ok(db
            .client()
            .await?
            .query_opt(LAUNCH_KEY, &[&launch_id])
            .await
            .map_err(db_error)?
            .map(launch_record))
    }

    pub(crate) async fn reserve_launch_key(
        &self,
        launch_id: String,
        fingerprint: String,
        now_ms: i64,
    ) -> Result<Option<LaunchKeyRecord>> {
        match &self.backend {
            SessionBackend::Sqlite(store) => {
                store
                    .db
                    .reserve_launch_key(launch_id, fingerprint, now_ms)
                    .await
            }
            SessionBackend::Postgres(store) => {
                reserve(&store.db, &launch_id, &fingerprint, now_ms, None).await
            }
        }
    }

    pub(crate) async fn reclaim_launch_key(
        &self,
        launch_id: String,
        fingerprint: String,
        expected_created_at_ms: i64,
        now_ms: i64,
        lease_ms: i64,
    ) -> Result<Option<LaunchKeyRecord>> {
        match &self.backend {
            SessionBackend::Sqlite(store) => {
                store
                    .db
                    .reclaim_launch_key(
                        launch_id,
                        fingerprint,
                        expected_created_at_ms,
                        now_ms,
                        lease_ms,
                    )
                    .await
            }
            SessionBackend::Postgres(store) => {
                reserve(
                    &store.db,
                    &launch_id,
                    &fingerprint,
                    now_ms,
                    (expected_created_at_ms < now_ms.saturating_sub(lease_ms))
                        .then_some(expected_created_at_ms),
                )
                .await
            }
        }
    }

    pub(crate) async fn delete_launch_key(
        &self,
        launch_id: String,
        session_id: String,
        created_at_ms: i64,
    ) -> Result<()> {
        let db = match &self.backend {
            SessionBackend::Sqlite(store) => {
                return store
                    .db
                    .delete_launch_key(launch_id, session_id, created_at_ms)
                    .await;
            }
            SessionBackend::Postgres(store) => &store.db,
        };
        db.client()
            .await?
            .execute(
                "DELETE FROM session_launch_keys
             WHERE launch_id=$1 AND session_id=$2 AND created_at_ms=$3 AND NOT published",
                &[&launch_id, &session_id, &created_at_ms],
            )
            .await
            .map_err(db_error)?;
        Ok(())
    }

    pub(crate) async fn set_launch_published(
        &self,
        launch_id: String,
        session_id: String,
    ) -> Result<()> {
        let db = match &self.backend {
            SessionBackend::Sqlite(store) => {
                return store.db.set_launch_published(launch_id, session_id).await;
            }
            SessionBackend::Postgres(store) => &store.db,
        };
        let changed = db.client().await?.execute(
            "UPDATE session_launch_keys SET published=TRUE WHERE launch_id=$1 AND session_id=$2",
            &[&launch_id, &session_id],
        ).await.map_err(db_error)?;
        if changed != 1 {
            return Err(AgentError::PublicationUnknown(
                "the launch mapping was discarded before publication".into(),
            ));
        }
        Ok(())
    }

    pub(crate) async fn release_launch_key(
        &self,
        launch_id: String,
        reserved_at_ms: i64,
    ) -> Result<()> {
        let db = match &self.backend {
            SessionBackend::Sqlite(store) => {
                return store.db.release_launch_key(launch_id, reserved_at_ms).await;
            }
            SessionBackend::Postgres(store) => &store.db,
        };
        db.client()
            .await?
            .execute(
                "DELETE FROM session_launch_keys
             WHERE launch_id=$1 AND session_id IS NULL AND created_at_ms=$2",
                &[&launch_id, &reserved_at_ms],
            )
            .await
            .map_err(db_error)?;
        Ok(())
    }
}

async fn ids(db: &PostgresStorage, sql: &str, parent: &str) -> Result<Vec<String>> {
    Ok(db
        .client()
        .await?
        .query(sql, &[&parent])
        .await
        .map_err(db_error)?
        .iter()
        .map(|row| row.get(0))
        .collect())
}

const LAUNCH_KEY: &str = "SELECT launch_id, fingerprint, session_id, policy, worktree, published, created_at_ms FROM session_launch_keys WHERE launch_id=$1";

fn launch_record(row: Row) -> LaunchKeyRecord {
    LaunchKeyRecord {
        launch_id: row.get(0),
        fingerprint: row.get(1),
        session_id: row.get(2),
        policy: row.get(3),
        worktree: row.get(4),
        published: row.get(5),
        created_at_ms: row.get(6),
    }
}

async fn reserve(
    db: &PostgresStorage,
    launch_id: &str,
    fingerprint: &str,
    now_ms: i64,
    stale: Option<i64>,
) -> Result<Option<LaunchKeyRecord>> {
    let mut client = db.client().await?;
    let tx = client.transaction().await.map_err(db_error)?;
    // The key can be released between the insert and the conflict read under READ COMMITTED.
    // Retry that insert so a missing row always means this transaction owns the reservation.
    let existing = loop {
        let inserted = tx
            .execute(
                "INSERT INTO session_launch_keys (launch_id, fingerprint, created_at_ms)
             VALUES ($1, $2, $3) ON CONFLICT (launch_id) DO NOTHING",
                &[&launch_id, &fingerprint, &now_ms],
            )
            .await
            .map_err(db_error)?;
        if inserted == 1 {
            break None;
        }
        if let Some(row) = tx
            .query_opt(&format!("{LAUNCH_KEY} FOR UPDATE"), &[&launch_id])
            .await
            .map_err(db_error)?
        {
            let record = launch_record(row);
            if record.session_id.is_none()
                && record.fingerprint == fingerprint
                && Some(record.created_at_ms) == stale
            {
                tx.execute(
                    "UPDATE session_launch_keys SET created_at_ms=$2 WHERE launch_id=$1",
                    &[&launch_id, &now_ms],
                )
                .await
                .map_err(db_error)?;
                break None;
            }
            break Some(record);
        }
    };
    tx.commit().await.map_err(db_error)?;
    Ok(existing)
}

/// Completes only this launch's reservation inside the Session creation transaction.
/// Losing the reservation rolls back the Session and all its ownership rows together.
pub(crate) async fn record_launch_key(
    tx: &Transaction<'_>,
    session_id: &str,
    launch: &LaunchKeyInput,
) -> Result<()> {
    let changed = tx
        .execute(
            "UPDATE session_launch_keys SET session_id=$2, policy=$3, worktree=$4
         WHERE launch_id=$1 AND session_id IS NULL AND fingerprint=$5 AND created_at_ms=$6",
            &[
                &launch.launch_id,
                &session_id,
                &launch.policy,
                &launch.worktree,
                &launch.fingerprint,
                &launch.reserved_at_ms,
            ],
        )
        .await
        .map_err(db_error)?;
    if changed != 1 {
        return Err(AgentError::Reloading("launch creation".into()));
    }
    Ok(())
}
