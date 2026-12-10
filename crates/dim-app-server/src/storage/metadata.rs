use super::{SessionStore, timeline::SessionBackend};
use dim_agent_capabilities::session_broadcast::{SessionNotice, notify};
use dim_agent_runtime::AgentError;
use rusqlite::{
    Connection, OptionalExtension, TransactionBehavior, params,
    types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, ValueRef},
};
use rutis::Ctx;
use rutis::host::CtxHost;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use tokio_util::task::TaskTracker;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TitleSource {
    Auto,
    Manual,
}
impl TitleSource {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Manual => "manual",
        }
    }
    pub(super) fn from_stored(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Auto),
            "manual" => Some(Self::Manual),
            _ => None,
        }
    }
}
impl ToSql for TitleSource {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(self.as_str().into())
    }
}
impl FromSql for TitleSource {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        Self::from_stored(value.as_str()?).ok_or(FromSqlError::InvalidType)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Title {
    pub text: String,
    pub source: TitleSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionMetadata {
    pub revision: u64,
    pub title: Option<Title>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TitleFields {
    pub title: Option<String>,
    pub title_source: Option<TitleSource>,
    pub title_revision: u64,
}
impl From<SessionMetadata> for TitleFields {
    fn from(metadata: SessionMetadata) -> Self {
        let (title, title_source) = match metadata.title {
            Some(Title { text, source }) => (Some(text), Some(source)),
            None => (None, None),
        };
        Self {
            title,
            title_source,
            title_revision: metadata.revision,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MetadataError {
    #[error("the title revision changed")]
    Conflict,
    #[error("the Session is not stored")]
    NotFound,
    #[error("{0}")]
    Storage(String),
}
impl From<AgentError> for MetadataError {
    fn from(error: AgentError) -> Self {
        Self::Storage(error.to_string())
    }
}
impl From<rusqlite::Error> for MetadataError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Storage(error.to_string())
    }
}

#[derive(Clone)]
pub(super) struct Titles(Arc<TitleWriter>);
struct TitleWriter {
    ctx: Ctx,
    admission: Mutex<()>,
    writes: TaskTracker,
    turn: tokio::sync::Mutex<()>,
}
impl Titles {
    pub(super) fn new(ctx: Ctx) -> Self {
        Self(Arc::new(TitleWriter {
            ctx,
            admission: Mutex::new(()),
            writes: TaskTracker::new(),
            turn: tokio::sync::Mutex::new(()),
        }))
    }
    pub(super) async fn close(&self) {
        {
            let _admission = self.0.admission.lock().unwrap();
            self.0.writes.close();
        }
        self.0.writes.wait().await;
    }
}
impl TitleWriter {
    async fn settle(
        self: Arc<Self>,
        backend: SessionBackend,
        session_id: String,
        expected_revision: u64,
        title: Option<Title>,
    ) -> Result<u64, MetadataError> {
        let _turn = self.turn.lock().await;
        #[cfg(feature = "testing")]
        testing::pause(&session_id).await;
        let revision = match backend {
            SessionBackend::Sqlite(timeline) => {
                let (id, written) = (session_id.clone(), title.clone());
                timeline
                    .db
                    .run(move |connection| {
                        Ok(write(connection, &id, expected_revision, written.as_ref()))
                    })
                    .await??
            }
            SessionBackend::Postgres(timeline) => {
                timeline
                    .db
                    .set_title(&session_id, expected_revision, title.as_ref())
                    .await?
            }
        };
        let data = TitleFields::from(SessionMetadata { revision, title });
        notify(
            &self.ctx,
            &session_id,
            SessionNotice {
                source: "SessionStore".into(),
                kind: "title".into(),
                data: serde_json::to_value(data).expect("title fields are JSON"),
            },
        );
        Ok(revision)
    }
}

#[rutis::service(name = "store")]
impl SessionStore {
    pub async fn metadata(&self, session_id: &str) -> Result<SessionMetadata, MetadataError> {
        match &self.backend {
            SessionBackend::Sqlite(timeline) => {
                let id = session_id.to_owned();
                timeline
                    .db
                    .run_read(move |connection| Ok(read(connection, &id)))
                    .await?
            }
            SessionBackend::Postgres(timeline) => timeline.db.metadata(session_id).await,
        }
    }
    pub fn set_title(
        &self,
        session_id: &str,
        expected_revision: u64,
        title: Option<Title>,
    ) -> impl Future<Output = Result<u64, MetadataError>> + Send + 'static {
        let titles = &self.titles.0;
        let admitted = {
            let _admission = titles.admission.lock().unwrap();
            if titles.writes.is_closed() {
                Err(MetadataError::Storage("SessionStore is closing".into()))
            } else {
                let write = titles.clone().settle(
                    self.backend.clone(),
                    session_id.to_owned(),
                    expected_revision,
                    title,
                );
                Ok(titles.writes.spawn_on(write, titles.ctx.handle()))
            }
        };
        async move {
            admitted?
                .await
                .map_err(|error| MetadataError::Storage(error.to_string()))?
        }
    }
}

pub(super) fn decode(row: &rusqlite::Row<'_>, first: usize) -> rusqlite::Result<SessionMetadata> {
    let revision = row
        .get::<_, Option<i64>>(first)?
        .map(|revision| {
            u64::try_from(revision)
                .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(first, revision))
        })
        .transpose()?;
    let text: Option<String> = row.get(first + 1)?;
    let source: Option<TitleSource> = row.get(first + 2)?;
    Ok(SessionMetadata {
        revision: revision.unwrap_or(0),
        title: text
            .zip(source)
            .map(|(text, source)| Title { text, source }),
    })
}
fn read(connection: &Connection, session_id: &str) -> Result<SessionMetadata, MetadataError> {
    connection
        .query_row(
            "SELECT m.revision, m.title, m.title_source FROM agent_sessions s \
             LEFT JOIN session_metadata m ON m.session_id = s.session_id WHERE s.session_id = ?1",
            [session_id],
            |row| decode(row, 0),
        )
        .optional()?
        .ok_or(MetadataError::NotFound)
}
fn write(
    connection: &mut Connection,
    session_id: &str,
    expected_revision: u64,
    title: Option<&Title>,
) -> Result<u64, MetadataError> {
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if read(&tx, session_id)?.revision != expected_revision {
        return Err(MetadataError::Conflict);
    }
    let revision = expected_revision + 1;
    tx.execute(
        "INSERT INTO session_metadata (session_id, revision, title, title_source) VALUES (?1, ?2, ?3, ?4) \
         ON CONFLICT (session_id) DO UPDATE SET revision = excluded.revision, title = excluded.title, \
         title_source = excluded.title_source",
        params![
            session_id,
            i64::try_from(revision).map_err(|error| MetadataError::Storage(error.to_string()))?,
            title.map(|title| &title.text),
            title.map(|title| title.source),
        ],
    )?;
    tx.commit()?;
    Ok(revision)
}

#[cfg(feature = "testing")]
pub mod testing {
    use std::sync::Mutex;
    use tokio::sync::oneshot;

    type Hold = (String, oneshot::Sender<()>, oneshot::Receiver<()>);
    static HOLDS: Mutex<Vec<Hold>> = Mutex::new(Vec::new());

    pub struct HeldWrite {
        arrived: oneshot::Receiver<()>,
        _release: oneshot::Sender<()>,
    }
    impl HeldWrite {
        pub async fn arrived(&mut self) {
            let _ = (&mut self.arrived).await;
        }
    }

    pub fn hold_title_write(session_id: &str) -> HeldWrite {
        let (arrive, arrived) = oneshot::channel();
        let (release, released) = oneshot::channel();
        HOLDS
            .lock()
            .unwrap()
            .push((session_id.to_owned(), arrive, released));
        HeldWrite {
            arrived,
            _release: release,
        }
    }

    pub(super) async fn pause(session_id: &str) {
        let hold = {
            let mut holds = HOLDS.lock().unwrap();
            let index = holds.iter().position(|(held, ..)| held == session_id);
            index.map(|index| holds.swap_remove(index))
        };
        if let Some((_, arrive, released)) = hold {
            let _ = arrive.send(());
            let _ = released.await;
        }
    }
}
