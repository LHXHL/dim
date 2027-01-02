use deadpool_postgres::{Manager, Pool};
use dim_agent_runtime::{AgentError, Result};
use dim_agent_types::EventKind;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};
use tokio_postgres::{CancelToken, Transaction, config::SslMode};
use tokio_postgres_rustls::MakeRustlsConnect;

pub(crate) mod agents;
pub(crate) mod catalog;
mod files;
#[cfg(test)]
mod fork_branch_tests;
pub(crate) mod import;
mod query;
mod request;
pub(crate) mod session;
mod timeline;
mod writer;
#[cfg(feature = "testing")]
pub use catalog::THREAD_TARGET_DEFAULT_SQL;
pub use timeline::PostgresTimelineStore;
pub(crate) use timeline::{
    append_batch, fork_branch_timeline, fork_timeline, insert_root, save_snapshot,
};

pub const FORMAT: i32 = 16;

const ADD_PLUGIN_RECORDS: &str = r#"CREATE TABLE plugin_records (
    store TEXT COLLATE "C" NOT NULL,
    key TEXT COLLATE "C" NOT NULL,
    revision BIGINT NOT NULL CHECK (revision > 0),
    body TEXT NOT NULL,
    PRIMARY KEY (store, key)
)"#;

const ADD_SESSION_ARCHIVE: &str = "ALTER TABLE agent_sessions ADD COLUMN IF NOT EXISTS archived_at_ms BIGINT CHECK (archived_at_ms IS NULL OR archived_at_ms >= 0);";

const ADD_BRANCH_TITLE: &str = "ALTER TABLE timeline_branches ADD COLUMN title BYTEA;
     ALTER TABLE timeline_branches ADD CONSTRAINT timeline_branches_title
         CHECK (branch_id <> 'main' OR title IS NULL)";

const ADD_WORKSPACE_GRANTS: &str =
    "ALTER TABLE session_grants DROP CONSTRAINT IF EXISTS session_grants_pkey;
ALTER TABLE session_grants ADD PRIMARY KEY (session_id, path, kind);
CREATE TABLE IF NOT EXISTS workspace_grants (
    workspace_root TEXT COLLATE \"C\" NOT NULL,
    path TEXT COLLATE \"C\" NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('file', 'dir')),
    mode TEXT NOT NULL CHECK (mode IN ('read', 'write')),
    created_at_ms BIGINT NOT NULL,
    last_used_ms BIGINT,
    PRIMARY KEY (workspace_root, path, kind)
);
CREATE INDEX IF NOT EXISTS workspace_grants_by_workspace ON workspace_grants (workspace_root);";

pub struct PostgresStorage {
    pool: Pool,
    tls: MakeRustlsConnect,
    store_id: String,
    initialized: OnceLock<()>,
    round_trip: Duration,
    pub(in crate::storage) output_root: OnceLock<PathBuf>,
    pub(super) launch_flights: Arc<Mutex<HashMap<String, u64>>>,
}

pub(crate) fn db_error(error: tokio_postgres::Error) -> AgentError {
    AgentError::Storage(match error.code() {
        Some(code) => format!("PostgreSQL operation failed (SQLSTATE {})", code.code()),
        None => format!("PostgreSQL {error}"),
    })
}

async fn target_format(tx: &Transaction<'_>) -> Result<Option<(i32, String)>> {
    tx.batch_execute("SELECT pg_advisory_xact_lock(42002415)")
        .await
        .map_err(db_error)?;
    let namespace = tx.query_one(
        "SELECT EXISTS(SELECT FROM pg_class WHERE relnamespace=current_schema()::regnamespace AND relname='dim_store_format'),
                EXISTS(SELECT FROM pg_class WHERE relnamespace=current_schema()::regnamespace AND relkind IN ('r','p','v','m','f','S'))",
        &[],
    ).await.map_err(db_error)?;
    if namespace.get::<_, bool>(0) {
        let row = tx
            .query_one(
                "SELECT version,store_id FROM dim_store_format WHERE singleton",
                &[],
            )
            .await
            .map_err(db_error)?;
        let version = row.try_get(0).map_err(db_error)?;
        if !matches!(version, 1..=FORMAT) {
            return Err(AgentError::Storage(format!(
                "unsupported PostgreSQL Session store format v{version}; supported formats are 1 through {} (upgraded on open) and {FORMAT}",
                FORMAT - 1
            )));
        }
        return Ok(Some((version, row.try_get(1).map_err(db_error)?)));
    }
    if namespace.get::<_, bool>(1) {
        return Err(AgentError::Storage(
            "PostgreSQL schema contains existing tables without a Session store format marker"
                .into(),
        ));
    }
    Ok(None)
}

async fn backfill_branch_titles(tx: &tokio_postgres::Transaction<'_>) -> Result<u64> {
    const PAGE: usize = 64;
    const FIRST_PAGE: &str = "SELECT b.session_id,b.branch_id,p.body FROM timeline_branches b
         LEFT JOIN timeline_events e ON e.session_id=b.session_id AND e.branch_id=b.parent
             AND e.sequence=b.create_anchor AND e.kind='branch/create'
         LEFT JOIN timeline_payloads p ON p.session_id=e.session_id AND p.branch_id=e.branch_id
             AND p.sequence=e.sequence
         WHERE b.branch_id<>'main'
         ORDER BY b.session_id,b.branch_id
         LIMIT 64";
    const NEXT_PAGE: &str = "SELECT b.session_id,b.branch_id,p.body FROM timeline_branches b
         LEFT JOIN timeline_events e ON e.session_id=b.session_id AND e.branch_id=b.parent
             AND e.sequence=b.create_anchor AND e.kind='branch/create'
         LEFT JOIN timeline_payloads p ON p.session_id=e.session_id AND p.branch_id=e.branch_id
             AND p.sequence=e.sequence
         WHERE b.branch_id<>'main' AND (b.session_id,b.branch_id)>($1,$2)
         ORDER BY b.session_id,b.branch_id
         LIMIT 64";
    const WRITE_PAGE: &str = "UPDATE timeline_branches AS b SET title=u.title
         FROM UNNEST($1::text[],$2::text[],$3::bytea[]) AS u(session_id,branch_id,title)
         WHERE b.session_id=u.session_id AND b.branch_id=u.branch_id";
    let mut cursor: Option<(String, String)> = None;
    let mut written = 0u64;
    loop {
        let rows = match &cursor {
            None => tx.query(FIRST_PAGE, &[]).await,
            Some((session, branch)) => tx.query(NEXT_PAGE, &[session, branch]).await,
        }
        .map_err(db_error)?;
        let page = rows.len();
        let mut sessions = Vec::with_capacity(page);
        let mut branches = Vec::with_capacity(page);
        let mut titles = Vec::with_capacity(page);
        for row in rows {
            let session: String = row.get(0);
            let branch: String = row.get(1);
            let body: Option<&[u8]> = row.get(2);
            let Some(body) = body else {
                return Err(AgentError::Storage(
                    "PostgreSQL branch directory has a child without its branch/create fact".into(),
                ));
            };
            let kind: EventKind = serde_json::from_slice(body).map_err(|error| {
                AgentError::Storage(format!("invalid stored Timeline JSON: {error}"))
            })?;
            let EventKind::BranchCreate(data) = kind else {
                return Err(AgentError::Storage(
                    "PostgreSQL branch/create payload is not a creation".into(),
                ));
            };
            cursor = Some((session.clone(), branch.clone()));
            sessions.push(session);
            branches.push(branch);
            titles.push(
                dim_agent_types::branch_title(data.title.as_deref(), &data.prompt).into_bytes(),
            );
        }
        if page > 0 {
            let updated = tx
                .execute(WRITE_PAGE, &[&sessions, &branches, &titles])
                .await
                .map_err(db_error)?;
            if updated as usize != page {
                return Err(AgentError::Storage(
                    "PostgreSQL branch title backfill missed its directory rows".into(),
                ));
            }
            written += updated;
        }
        if page < PAGE {
            break;
        }
    }
    let children: i64 = tx
        .query_one(
            "SELECT count(*) FROM timeline_branches WHERE branch_id<>'main'",
            &[],
        )
        .await
        .map_err(db_error)?
        .get(0);
    if children as u64 != written {
        return Err(AgentError::Storage(
            "PostgreSQL branch directory has a child without its branch/create fact".into(),
        ));
    }
    Ok(written)
}

impl PostgresStorage {
    pub async fn open(url: &str) -> Result<Arc<Self>> {
        Self::connect(url, true).await
    }

    async fn connect(url: &str, admit: bool) -> Result<Arc<Self>> {
        let mut config: tokio_postgres::Config = url.parse().map_err(|_| {
            AgentError::InvalidInput("invalid PostgreSQL connection configuration".into())
        })?;
        if config.get_ssl_mode() != SslMode::Disable {
            config.ssl_mode(SslMode::Require);
        }
        if config.get_connect_timeout().is_none() {
            config.connect_timeout(Duration::from_secs(5));
        }
        let mut roots =
            rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
        let tls = MakeRustlsConnect::new(
            rustls::ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .map_err(|_| AgentError::Storage("PostgreSQL TLS setup failed".into()))?
            .with_root_certificates(roots)
            .with_no_client_auth(),
        );
        let pool = Pool::builder(Manager::new(config, tls.clone()))
            .build()
            .map_err(|_| AgentError::Storage("PostgreSQL pool setup failed".into()))?;
        let mut client = pool
            .get()
            .await
            .map_err(|_| AgentError::Storage("PostgreSQL connection unavailable".into()))?;
        let started = Instant::now();
        client.simple_query("SELECT 1").await.map_err(db_error)?;
        let round_trip = started.elapsed();
        let tx = client.transaction().await.map_err(db_error)?;
        let target = target_format(&tx).await?;
        let (version, store_id) = match target {
            Some((version, id)) => (Some(version), id),
            None => (None, uuid::Uuid::new_v4().to_string()),
        };
        let store = Arc::new(Self {
            pool,
            tls,
            store_id,
            initialized: OnceLock::new(),
            round_trip,
            output_root: OnceLock::new(),
            launch_flights: Default::default(),
        });
        if admit {
            store.admit_format(&tx, version).await?;
        }
        tx.commit().await.map_err(db_error)?;
        if admit || version.is_some() {
            store.initialized.get_or_init(|| ());
        }
        Ok(store)
    }

    async fn checked_format(&self, tx: &Transaction<'_>) -> Result<Option<i32>> {
        match target_format(tx).await? {
            Some((version, id)) if id == self.store_id => Ok(Some(version)),
            None if self.initialized.get().is_none() => Ok(None),
            _ => Err(AgentError::Storage(
                "PostgreSQL Session store identity changed during admission".into(),
            )),
        }
    }

    pub(super) async fn admit(&self) -> Result<()> {
        let mut client = self.client().await?;
        let tx = client.transaction().await.map_err(db_error)?;
        let version = self.checked_format(&tx).await?;
        self.admit_format(&tx, version).await?;
        tx.commit().await.map_err(db_error)?;
        self.initialized.get_or_init(|| ());
        Ok(())
    }

    async fn admit_format(&self, tx: &Transaction<'_>, version: Option<i32>) -> Result<()> {
        if version.is_none() {
            tx.batch_execute(include_str!("postgres/schema.sql"))
                .await
                .map_err(db_error)?;
            tx.batch_execute(ADD_BRANCH_TITLE).await.map_err(db_error)?;
            tx.batch_execute(include_str!("postgres/request.sql"))
                .await
                .map_err(db_error)?;
            tx.batch_execute(include_str!("postgres/session.sql"))
                .await
                .map_err(db_error)?;
            tx.batch_execute(include_str!("postgres/catalog.sql"))
                .await
                .map_err(db_error)?;
            tx.batch_execute(include_str!("postgres/agents.sql"))
                .await
                .map_err(db_error)?;
            tx.batch_execute(include_str!("postgres/files.sql"))
                .await
                .map_err(db_error)?;
            tx.batch_execute(include_str!("postgres/import.sql"))
                .await
                .map_err(db_error)?;
            tx.batch_execute(ADD_PLUGIN_RECORDS)
                .await
                .map_err(db_error)?;
            tx.execute(
                "INSERT INTO dim_store_format VALUES (true,$1,$2)",
                &[&FORMAT, &self.store_id],
            )
            .await
            .map_err(db_error)?;
        } else {
            if matches!(version, Some(1 | 2)) {
                request::upgrade(tx).await?;
            }
            if matches!(version, Some(1..=3)) {
                tx.batch_execute(ADD_BRANCH_TITLE).await.map_err(db_error)?;
                backfill_branch_titles(tx).await?;
            }
            if matches!(version, Some(1..=6)) {
                tx.batch_execute(ADD_WORKSPACE_GRANTS)
                    .await
                    .map_err(db_error)?;
            }
            if matches!(version, Some(1..=8)) {
                tx.batch_execute(ADD_SESSION_ARCHIVE)
                    .await
                    .map_err(db_error)?;
            }
            if matches!(version, Some(1..=15)) {
                tx.batch_execute(ADD_PLUGIN_RECORDS)
                    .await
                    .map_err(db_error)?;
            }
            if version.is_some_and(|v| v < FORMAT) {
                tx.execute(
                    "UPDATE dim_store_format SET version=$1 WHERE singleton",
                    &[&FORMAT],
                )
                .await
                .map_err(db_error)?;
            }
        }
        Ok(())
    }

    pub fn store_id(&self) -> &str {
        &self.store_id
    }

    pub fn set_output_root(&self, path: PathBuf) -> Result<()> {
        if self.output_root.get_or_init(|| path.clone()) != &path {
            return Err(AgentError::Storage(
                "PostgreSQL output root already configured".into(),
            ));
        }
        Ok(())
    }

    pub(crate) async fn client(&self) -> Result<deadpool_postgres::Object> {
        self.pool
            .get()
            .await
            .map_err(|_| AgentError::Storage("PostgreSQL connection unavailable".into()))
    }

    pub(crate) async fn cancel(&self, token: CancelToken) -> Result<()> {
        token.cancel_query(self.tls.clone()).await.map_err(db_error)
    }
}
