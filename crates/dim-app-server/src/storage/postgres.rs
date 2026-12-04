//! PostgreSQL Session storage. Each checkout owns one connection for the lifetime
//! of its transaction. Connection errors never include connection parameters.
use deadpool_postgres::{Manager, Pool};
use dim_agent_runtime::{AgentError, Result};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};
use tokio_postgres::{CancelToken, config::SslMode};
use tokio_postgres_rustls::MakeRustlsConnect;

pub(crate) mod agents;
pub(crate) mod catalog;
mod files;
pub(crate) mod import;
mod query;
pub(crate) mod session;
mod timeline;
mod writer;
pub use timeline::PostgresTimelineStore;
pub(crate) use timeline::{append_batch, fork_timeline, insert_root, save_snapshot};

pub struct PostgresStorage {
    pool: Pool,
    tls: MakeRustlsConnect,
    store_id: String,
    round_trip: Duration,
    pub(in crate::storage) output_root: OnceLock<PathBuf>,
    pub(super) launch_flights: Arc<Mutex<HashMap<String, u64>>>,
}

pub(crate) fn db_error(error: tokio_postgres::Error) -> AgentError {
    // Database details may contain the complete input row (including user or
    // provider content). Only SQLSTATE and the driver's operation are public.
    AgentError::Storage(match error.code() {
        Some(code) => format!("PostgreSQL operation failed (SQLSTATE {})", code.code()),
        None => format!("PostgreSQL {error}"),
    })
}

impl PostgresStorage {
    pub async fn open(url: &str) -> Result<Arc<Self>> {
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
        tx.batch_execute("SELECT pg_advisory_xact_lock(42002415)")
            .await
            .map_err(db_error)?;
        let namespace = tx.query_one(
            "SELECT EXISTS(SELECT FROM pg_class WHERE relnamespace=current_schema()::regnamespace AND relname='dim_store_format'),
                    EXISTS(SELECT FROM pg_class WHERE relnamespace=current_schema()::regnamespace AND relkind IN ('r','p','v','m','f','S'))",
            &[],
        ).await.map_err(db_error)?;
        let store_id = if namespace.get::<_, bool>(0) {
            let row = tx
                .query_one(
                    "SELECT version,store_id FROM dim_store_format WHERE singleton",
                    &[],
                )
                .await
                .map_err(db_error)?;
            if row.try_get::<_, i32>(0).map_err(db_error)? != 1 {
                return Err(AgentError::Storage(
                    "unsupported PostgreSQL Session store format".into(),
                ));
            }
            row.try_get(1).map_err(db_error)?
        } else {
            if namespace.get::<_, bool>(1) {
                return Err(AgentError::Storage("PostgreSQL schema contains existing tables without a Session store format marker".into()));
            }
            tx.batch_execute(include_str!("postgres/schema.sql"))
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
            let id = uuid::Uuid::new_v4().to_string();
            tx.execute("INSERT INTO dim_store_format VALUES (true,1,$1)", &[&id])
                .await
                .map_err(db_error)?;
            id
        };
        tx.commit().await.map_err(db_error)?;
        Ok(Arc::new(Self {
            pool,
            tls,
            store_id,
            round_trip,
            output_root: OnceLock::new(),
            launch_flights: Default::default(),
        }))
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
