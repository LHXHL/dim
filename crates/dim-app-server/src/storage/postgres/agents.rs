use super::{PostgresStorage, db_error};
use crate::{
    agents::agent_records::{AgentDeleteOutcome, AgentRecord, SessionOwner, UnfinishedOwned},
    protocol::PROTOCOL_VERSION,
    storage::{
        LaunchKeyInput, LaunchKeyLookup, LaunchKeyRecord, SessionStore, timeline::SessionBackend,
    },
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

    pub(crate) async fn launch_key(
        &self,
        lookup: LaunchKeyLookup,
    ) -> Result<Option<LaunchKeyRecord>> {
        let db = match &self.backend {
            SessionBackend::Sqlite(store) => return store.db.launch_key(lookup).await,
            SessionBackend::Postgres(store) => &store.db,
        };
        let (query, id) = match lookup {
            LaunchKeyLookup::Launch(id) => (LAUNCH_KEY, id),
            LaunchKeyLookup::PublishedSession(id) => (
                "SELECT launch_id, fingerprint, session_id, policy, worktree, published, created_at_ms \
                 FROM session_launch_keys WHERE session_id=$1 AND published",
                id,
            ),
        };
        Ok(db
            .client()
            .await?
            .query_opt(query, &[&id])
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

pub(crate) async fn agent_record(store: &SessionStore, id: &str) -> Result<Option<AgentRecord>> {
    let db = match &store.backend {
        SessionBackend::Sqlite(store) => return store.db.agent(id).await,
        SessionBackend::Postgres(store) => &store.db,
    };
    let row = db
        .client()
        .await?
        .query_opt(
            "SELECT agent_id, profile, is_default, owner_session_id \
             FROM agents WHERE agent_id=$1",
            &[&id],
        )
        .await
        .map_err(db_error)?;
    Ok(row.map(|row| AgentRecord {
        id: row.get(0),
        profile: serde_json::from_str(row.get(1)).map_err(|error| error.to_string()),
        default: row.get(2),
        owner: row.get(3),
    }))
}

pub(crate) async fn update_agent_profile(
    store: &SessionStore,
    id: &str,
    profile: &AgentProfile,
) -> Result<bool> {
    let db = match &store.backend {
        SessionBackend::Sqlite(store) => return store.db.update_profile(id, profile).await,
        SessionBackend::Postgres(store) => &store.db,
    };
    update_profile_postgres(db, id, profile).await
}

pub(crate) async fn delete_agent_if_unused(
    store: &SessionStore,
    id: &str,
) -> Result<AgentDeleteOutcome> {
    let db = match &store.backend {
        SessionBackend::Sqlite(store) => return store.db.delete_if_unused(id).await,
        SessionBackend::Postgres(store) => &store.db,
    };
    delete_if_unused_postgres(db, id).await
}

async fn update_profile_postgres(
    db: &PostgresStorage,
    id: &str,
    profile: &AgentProfile,
) -> Result<bool> {
    let text =
        serde_json::to_string(profile).map_err(|error| AgentError::Storage(error.to_string()))?;
    let changed = db
        .client()
        .await?
        .execute(
            "UPDATE agents SET profile=$2 \
             WHERE agent_id=$1 AND NOT is_default AND owner_session_id IS NULL",
            &[&id, &text],
        )
        .await
        .map_err(db_error)?;
    Ok(changed == 1)
}

async fn delete_if_unused_postgres(db: &PostgresStorage, id: &str) -> Result<AgentDeleteOutcome> {
    let mut client = db.client().await?;
    let tx = client.transaction().await.map_err(db_error)?;
    let Some(row) = tx
        .query_opt(
            "SELECT is_default, owner_session_id FROM agents WHERE agent_id=$1 FOR UPDATE",
            &[&id],
        )
        .await
        .map_err(db_error)?
    else {
        tx.commit().await.map_err(db_error)?;
        return Ok(AgentDeleteOutcome::Missing);
    };
    if row.get::<_, bool>(0) || row.get::<_, Option<&str>>(1).is_some() {
        tx.commit().await.map_err(db_error)?;
        return Ok(AgentDeleteOutcome::Missing);
    }
    let in_use: bool = tx
        .query_one(
            "SELECT EXISTS(SELECT 1 FROM session_owners WHERE agent_id=$1)",
            &[&id],
        )
        .await
        .map_err(db_error)?
        .get(0);
    if in_use {
        tx.commit().await.map_err(db_error)?;
        return Ok(AgentDeleteOutcome::InUse);
    }
    let deleted = match tx
        .execute(
            "DELETE FROM agents \
             WHERE agent_id=$1 AND NOT is_default AND owner_session_id IS NULL",
            &[&id],
        )
        .await
    {
        Ok(deleted) => deleted,
        Err(error)
            if error.code() == Some(&tokio_postgres::error::SqlState::FOREIGN_KEY_VIOLATION) =>
        {
            return Ok(AgentDeleteOutcome::InUse);
        }
        Err(error) => return Err(db_error(error)),
    };
    tx.commit().await.map_err(db_error)?;
    Ok(if deleted == 1 {
        AgentDeleteOutcome::Deleted
    } else {
        AgentDeleteOutcome::Missing
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use deadpool_postgres::{Manager, Pool};
    use std::sync::OnceLock;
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
            body.extend_from_slice(&0i16.to_be_bytes());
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

    #[tokio::test]
    async fn postgres_agent_update_and_delete_if_unused_wire_parity() {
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
            let len = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
            let mut startup = vec![0u8; len.saturating_sub(8)];
            if socket.read_exact(&mut startup).await.is_err() {
                return;
            }
            let mut ready = Vec::new();
            ready.extend_from_slice(&[b'R', 0, 0, 0, 8, 0, 0, 0, 0]);
            ready.extend_from_slice(&[b'K', 0, 0, 0, 12, 0, 0, 0, 7, 0, 0, 0, 9]);
            ready.extend_from_slice(&[b'Z', 0, 0, 0, 5, b'I']);
            if socket.write_all(&ready).await.is_err() {
                return;
            }

            let mut statements: HashMap<String, String> = HashMap::new();
            let mut last_stmt = String::new();
            let mut last_params: Vec<Vec<u8>> = Vec::new();
            let mut in_tx = false;
            loop {
                let mut msg = [0u8; 5];
                if socket.read_exact(&mut msg).await.is_err() {
                    break;
                }
                let tag = msg[0];
                let body_len = u32::from_be_bytes([msg[1], msg[2], msg[3], msg[4]]) as usize - 4;
                let mut body = vec![0u8; body_len];
                if socket.read_exact(&mut body).await.is_err() {
                    break;
                }
                match tag {
                    b'Q' => {
                        let query = std::str::from_utf8(&body)
                            .unwrap_or("")
                            .trim_end_matches('\0');
                        let mut out = Vec::new();
                        if query.starts_with("BEGIN") {
                            in_tx = true;
                            out.extend_from_slice(&frame(b'C', b"BEGIN\0"));
                        } else if query.starts_with("COMMIT") {
                            in_tx = false;
                            out.extend_from_slice(&frame(b'C', b"COMMIT\0"));
                        } else if query.starts_with("ROLLBACK") {
                            in_tx = false;
                            out.extend_from_slice(&frame(b'C', b"ROLLBACK\0"));
                        } else {
                            out.extend_from_slice(&frame(b'C', b"OK\0"));
                        }
                        out.extend_from_slice(&frame(b'Z', &[if in_tx { b'T' } else { b'I' }]));
                        if socket.write_all(&out).await.is_err() {
                            break;
                        }
                    }
                    b'P' => {
                        let mut parts = body.split(|&b| b == 0);
                        let name = std::str::from_utf8(parts.next().unwrap_or(&[]))
                            .unwrap_or("")
                            .to_owned();
                        let query = std::str::from_utf8(parts.next().unwrap_or(&[]))
                            .unwrap_or("")
                            .to_owned();
                        sql_log.lock().unwrap().push(query.clone());
                        statements.insert(name.clone(), query);
                        last_stmt = name;
                    }
                    b'D' => {
                        let kind = body[0];
                        let name = std::str::from_utf8(&body[1..])
                            .unwrap_or("")
                            .trim_end_matches('\0');
                        let sql = statements.get(name).map(String::as_str).unwrap_or("");
                        let mut out = Vec::new();
                        out.extend_from_slice(&frame(b'1', &[]));
                        if kind == b'S' {
                            let param_oids: &[i32] = if sql.starts_with("UPDATE agents") {
                                &[25, 25]
                            } else {
                                &[25]
                            };
                            let mut pd = Vec::new();
                            pd.extend_from_slice(&(param_oids.len() as i16).to_be_bytes());
                            for oid in param_oids {
                                pd.extend_from_slice(&oid.to_be_bytes());
                            }
                            out.extend_from_slice(&frame(b't', &pd));
                            if sql.starts_with("SELECT is_default") {
                                out.extend_from_slice(&row_description(&[
                                    ("is_default", 16, 1),
                                    ("owner_session_id", 25, -1),
                                ]));
                            } else if sql.starts_with("SELECT EXISTS") {
                                out.extend_from_slice(&row_description(&[("exists", 16, 1)]));
                            } else {
                                out.extend_from_slice(&frame(b'n', &[]));
                            }
                        }
                        if socket.write_all(&out).await.is_err() {
                            break;
                        }
                    }
                    b'B' => {
                        let (stmt, params) = parse_bind(&body);
                        last_stmt = stmt;
                        last_params = params;
                    }
                    b'E' => {
                        let sql = statements.get(&last_stmt).map(String::as_str).unwrap_or("");
                        let id = last_params
                            .first()
                            .and_then(|bytes| std::str::from_utf8(bytes).ok())
                            .unwrap_or("");
                        let mut out = Vec::new();
                        out.extend_from_slice(&frame(b'2', &[]));
                        if sql.starts_with("UPDATE agents") {
                            let tag = if id == "custom-1" {
                                b"UPDATE 1\0".as_slice()
                            } else {
                                b"UPDATE 0\0".as_slice()
                            };
                            out.extend_from_slice(&frame(b'C', tag));
                        } else if sql.starts_with("SELECT is_default") {
                            match id {
                                "custom-free" | "custom-busy" => {
                                    out.extend_from_slice(&data_row(&[Some(&[0u8]), None]));
                                    out.extend_from_slice(&frame(b'C', b"SELECT 1\0"));
                                }
                                "default-agent" => {
                                    out.extend_from_slice(&data_row(&[Some(&[1u8]), None]));
                                    out.extend_from_slice(&frame(b'C', b"SELECT 1\0"));
                                }
                                _ => {
                                    out.extend_from_slice(&frame(b'C', b"SELECT 0\0"));
                                }
                            }
                        } else if sql.starts_with("SELECT EXISTS") {
                            let flag: &[u8] = if id == "custom-busy" { &[1u8] } else { &[0u8] };
                            out.extend_from_slice(&data_row(&[Some(flag)]));
                            out.extend_from_slice(&frame(b'C', b"SELECT 1\0"));
                        } else if sql.starts_with("DELETE FROM agents") {
                            out.extend_from_slice(&frame(b'C', b"DELETE 1\0"));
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
        let storage = Arc::new(PostgresStorage {
            pool,
            tls,
            store_id: "test-store".into(),
            initialized: OnceLock::new(),
            round_trip: Duration::from_millis(1),
            output_root: OnceLock::new(),
            launch_flights: Default::default(),
        });
        let profile = AgentProfile {
            name: "Updated".into(),
            description: "Desc".into(),
            system_prompt: "Prompt".into(),
            tools: Some(vec!["read".into()]),
            skills: None,
            model: None,
        };
        assert!(
            update_profile_postgres(&storage, "custom-1", &profile)
                .await
                .unwrap()
        );
        assert!(
            !update_profile_postgres(&storage, "missing", &profile)
                .await
                .unwrap()
        );

        assert_eq!(
            delete_if_unused_postgres(&storage, "custom-free")
                .await
                .unwrap(),
            AgentDeleteOutcome::Deleted
        );
        assert_eq!(
            delete_if_unused_postgres(&storage, "custom-busy")
                .await
                .unwrap(),
            AgentDeleteOutcome::InUse
        );
        assert_eq!(
            delete_if_unused_postgres(&storage, "default-agent")
                .await
                .unwrap(),
            AgentDeleteOutcome::Missing
        );
        assert_eq!(
            delete_if_unused_postgres(&storage, "absent").await.unwrap(),
            AgentDeleteOutcome::Missing
        );

        let sql = captured_sql.lock().unwrap().clone();
        assert!(
            sql.iter().any(|query| query.starts_with(
                "UPDATE agents SET profile=$2 WHERE agent_id=$1 AND NOT is_default AND owner_session_id IS NULL"
            )),
            "{sql:?}"
        );
        assert!(
            sql.iter().any(|query| query
                .starts_with("SELECT EXISTS(SELECT 1 FROM session_owners WHERE agent_id=$1)")),
            "{sql:?}"
        );
        assert!(
            sql.iter().any(|query| query.starts_with(
                "DELETE FROM agents WHERE agent_id=$1 AND NOT is_default AND owner_session_id IS NULL"
            )),
            "{sql:?}"
        );

        server.abort();
    }
}
