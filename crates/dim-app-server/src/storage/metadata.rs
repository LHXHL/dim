use super::{SessionStore, timeline::SessionBackend};
use dim_agent_capabilities::session_broadcast::{SessionNotice, notify};
pub use dim_agent_capabilities::{MetadataError, SessionMetadata, Title, TitleSource};
use rusqlite::{
    Connection, OptionalExtension, TransactionBehavior, params,
    types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, ValueRef},
};
use rutis::Ctx;
use rutis::host::CtxHost;
use serde::Serialize;
use std::sync::{Arc, Mutex};
use tokio_util::task::TaskTracker;

struct StoredTitleSource(TitleSource);
impl ToSql for StoredTitleSource {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(self.0.as_str().into())
    }
}
impl FromSql for StoredTitleSource {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        TitleSource::from_stored(value.as_str()?)
            .map(StoredTitleSource)
            .ok_or(FromSqlError::InvalidType)
    }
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

fn sql_error(error: rusqlite::Error) -> MetadataError {
    MetadataError::Storage(error.to_string())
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
    let source: Option<StoredTitleSource> = row.get(first + 2)?;
    Ok(SessionMetadata {
        revision: revision.unwrap_or(0),
        title: text.zip(source).map(|(text, source)| Title {
            text,
            source: source.0,
        }),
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
        .optional()
        .map_err(sql_error)?
        .ok_or(MetadataError::NotFound)
}
fn write(
    connection: &mut Connection,
    session_id: &str,
    expected_revision: u64,
    title: Option<&Title>,
) -> Result<u64, MetadataError> {
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql_error)?;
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
            title.map(|title| StoredTitleSource(title.source)),
        ],
    )
    .map_err(sql_error)?;
    tx.commit().map_err(sql_error)?;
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
