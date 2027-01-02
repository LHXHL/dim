use super::{postgres::db_error, timeline::SessionBackend};
use dim_agent_capabilities::file_storage::plugin_records::{
    CommitRecords, PAGE_BYTES, PluginRecord, ReadRecords, RecordChange, RecordError, RecordPage,
    RecordStore, RecordsCommitted, Revision,
};
use futures_util::TryStreamExt;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use rutis::host::BoxFuture;
use tokio_postgres::{IsolationLevel, types::ToSql};
use tokio_util::sync::CancellationToken;

const HEAD: &str = "SELECT revision FROM plugin_records WHERE store=$1 AND key=''";
const ROWS: &str = "SELECT key,revision,body FROM plugin_records
    WHERE store=$1 AND key>$2 ORDER BY key LIMIT $3";
const CREATE: &str = "INSERT INTO plugin_records(store,key,revision,body) VALUES ($1,'',1,'')
    ON CONFLICT(store,key) DO NOTHING";
const ADVANCE: &str = "UPDATE plugin_records SET revision=revision+1
    WHERE store=$1 AND key='' AND revision=$2";
const INSERT: &str = "INSERT INTO plugin_records(store,key,revision,body) VALUES ($1,$2,$3,$4)
    ON CONFLICT(store,key) DO NOTHING";
const REPLACE: &str = "UPDATE plugin_records SET revision=$1,body=$2 WHERE store=$3 AND key=$4";
const DELETE: &str = "DELETE FROM plugin_records WHERE store=$1 AND key=$2";

fn storage(error: impl std::fmt::Display) -> RecordError {
    RecordError::Storage {
        message: error.to_string(),
    }
}

fn postgres(error: tokio_postgres::Error) -> RecordError {
    match error.code().map(|code| code.code()) {
        Some("40001" | "40P01" | "55P03") => RecordError::Busy,
        _ => storage(db_error(error)),
    }
}

fn commit_error(error: RecordError) -> RecordError {
    match error {
        RecordError::Storage { message } => RecordError::CommitUnknown { message },
        other => other,
    }
}

fn sqlite(error: rusqlite::Error) -> RecordError {
    match error.sqlite_error_code() {
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked) => {
            RecordError::Busy
        }
        _ => storage(error),
    }
}

fn check(cancel: &CancellationToken) -> Result<(), RecordError> {
    if cancel.is_cancelled() {
        return Err(RecordError::Cancelled);
    }
    Ok(())
}

struct Reader {
    page: RecordPage,
    remaining: usize,
    limit: usize,
}

impl Reader {
    fn new(
        request: &ReadRecords,
        revision: Option<i64>,
        shared: bool,
    ) -> Result<Self, RecordError> {
        if revision.is_some_and(|n| n <= 0) {
            return Err(RecordError::Corrupt);
        }
        let revision = Revision(revision.unwrap_or_default());
        if request.at.is_some_and(|at| at != revision) {
            return Err(RecordError::Conflict);
        }
        Ok(Self {
            page: RecordPage {
                revision,
                records: Vec::new(),
                shared,
                next: None,
            },
            remaining: PAGE_BYTES,
            limit: usize::from(request.limit),
        })
    }

    fn push(&mut self, key: String, revision: i64, body: String) -> Result<bool, RecordError> {
        if !(1..=self.page.revision.0).contains(&revision) {
            return Err(RecordError::Corrupt);
        }
        if self.page.records.len() == self.limit
            || (!self.page.records.is_empty() && body.len() > self.remaining)
        {
            self.page.next = self.page.records.last().map(|row| row.key.clone());
            return Ok(false);
        }
        self.remaining = self.remaining.saturating_sub(body.len());
        self.page.records.push(PluginRecord {
            key,
            revision: Revision(revision),
            body,
        });
        Ok(true)
    }
}

fn sqlite_read(
    db: &mut Connection,
    request: ReadRecords,
    cancel: CancellationToken,
) -> Result<RecordPage, RecordError> {
    check(&cancel)?;
    let tx = db.transaction().map_err(sqlite)?;
    let revision = tx
        .query_row(HEAD, [&request.store], |row| row.get(0))
        .optional()
        .map_err(sqlite)?;
    let mut reader = Reader::new(&request, revision, false)?;
    if request.limit > 0 {
        let mut statement = tx.prepare_cached(ROWS).map_err(sqlite)?;
        let mut rows = statement
            .query(params![
                request.store,
                request.after.unwrap_or_default(),
                request.limit + 1
            ])
            .map_err(sqlite)?;
        while let Some(row) = rows.next().map_err(sqlite)? {
            check(&cancel)?;
            if !reader.push(
                row.get(0).map_err(sqlite)?,
                row.get(1).map_err(sqlite)?,
                row.get(2).map_err(sqlite)?,
            )? {
                break;
            }
        }
    }
    tx.commit().map_err(sqlite)?;
    Ok(reader.page)
}

async fn pg_read(
    pg: &super::PostgresStorage,
    request: ReadRecords,
    cancel: CancellationToken,
) -> Result<RecordPage, RecordError> {
    let mut client = pg.client().await.map_err(storage)?;
    let tx = client
        .build_transaction()
        .isolation_level(IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()
        .await
        .map_err(postgres)?;
    let revision = tx
        .query_opt(HEAD, &[&request.store])
        .await
        .map_err(postgres)?
        .map(|row| row.get(0));
    let mut reader = Reader::new(&request, revision, true)?;
    if request.limit > 0 {
        let after = request.after.unwrap_or_default();
        let limit = i64::from(request.limit) + 1;
        let args: [&(dyn ToSql + Sync); 3] = [&request.store, &after, &limit];
        let rows = tx.query_raw(ROWS, args).await.map_err(postgres)?;
        tokio::pin!(rows);
        while let Some(row) = rows.try_next().await.map_err(postgres)? {
            check(&cancel)?;
            if !reader.push(row.get(0), row.get(1), row.get(2))? {
                break;
            }
        }
    }
    tx.commit().await.map_err(postgres)?;
    Ok(reader.page)
}

fn sqlite_commit(
    db: &mut Connection,
    request: CommitRecords,
    cancel: CancellationToken,
) -> Result<RecordsCommitted, RecordError> {
    check(&cancel)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sqlite)?;
    let store = &request.store;
    let base = request.base.0;
    let revision = base + 1;
    let changed = if base == 0 {
        tx.execute(CREATE, [store])
    } else {
        tx.execute(ADVANCE, params![store, base])
    }
    .map_err(sqlite)?;
    if changed != 1 {
        return Err(RecordError::Conflict);
    }
    for change in request.changes {
        check(&cancel)?;
        let changed = match change {
            RecordChange::Insert { key, body } => tx
                .prepare_cached(INSERT)
                .map_err(sqlite)?
                .execute(params![store, key, revision, body]),
            RecordChange::Replace { key, body } => tx
                .prepare_cached(REPLACE)
                .map_err(sqlite)?
                .execute(params![revision, body, store, key]),
            RecordChange::Delete { key } => tx
                .prepare_cached(DELETE)
                .map_err(sqlite)?
                .execute(params![store, key]),
        }
        .map_err(sqlite)?;
        if changed != 1 {
            return Err(RecordError::Conflict);
        }
    }
    check(&cancel)?;
    tx.commit().map_err(sqlite).map_err(commit_error)?;
    Ok(RecordsCommitted {
        revision: Revision(revision),
    })
}

async fn pg_commit(
    pg: &super::PostgresStorage,
    request: CommitRecords,
    cancel: CancellationToken,
) -> Result<RecordsCommitted, RecordError> {
    const INSERT_ROWS: &str = "INSERT INTO plugin_records(store,key,revision,body)
        SELECT $1, k, $2, b FROM unnest($3::text[], $4::text[]) AS changes(k,b)
        ON CONFLICT(store,key) DO NOTHING";
    const REPLACE_ROWS: &str = "UPDATE plugin_records SET revision=$2,body=b
        FROM unnest($3::text[], $4::text[]) AS changes(k,b) WHERE store=$1 AND key=k";
    const DELETE_ROWS: &str = "DELETE FROM plugin_records WHERE store=$1 AND key=ANY($2::text[])";
    let mut inserts = (Vec::new(), Vec::new());
    let mut replacements = (Vec::new(), Vec::new());
    let mut deletes = Vec::new();
    for change in request.changes {
        match change {
            RecordChange::Insert { key, body } => {
                inserts.0.push(key);
                inserts.1.push(body);
            }
            RecordChange::Replace { key, body } => {
                replacements.0.push(key);
                replacements.1.push(body);
            }
            RecordChange::Delete { key } => deletes.push(key),
        }
    }
    let mut client = pg.client().await.map_err(storage)?;
    let tx = client.transaction().await.map_err(postgres)?;
    let store = &request.store;
    let base = request.base.0;
    let revision = base + 1;
    let changed = if base == 0 {
        tx.execute(CREATE, &[store]).await
    } else {
        tx.execute(ADVANCE, &[store, &base]).await
    }
    .map_err(postgres)?;
    if changed != 1 {
        return Err(RecordError::Conflict);
    }
    for (sql, (keys, bodies)) in [(INSERT_ROWS, inserts), (REPLACE_ROWS, replacements)] {
        if keys.is_empty() {
            continue;
        }
        check(&cancel)?;
        let changed = tx
            .execute(sql, &[store, &revision, &keys, &bodies])
            .await
            .map_err(postgres)?;
        if changed != keys.len() as u64 {
            return Err(RecordError::Conflict);
        }
    }
    if !deletes.is_empty() {
        check(&cancel)?;
        let changed = tx
            .execute(DELETE_ROWS, &[store, &deletes])
            .await
            .map_err(postgres)?;
        if changed != deletes.len() as u64 {
            return Err(RecordError::Conflict);
        }
    }
    check(&cancel)?;
    tx.commit().await.map_err(postgres).map_err(commit_error)?;
    Ok(RecordsCommitted {
        revision: Revision(revision),
    })
}

impl RecordStore for SessionBackend {
    fn read(
        &self,
        request: ReadRecords,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<RecordPage, RecordError>> {
        Box::pin(async move {
            check(&cancel)?;
            match self {
                Self::Sqlite(store) => store
                    .db
                    .run_read(move |db| Ok(sqlite_read(db, request, cancel)))
                    .await
                    .map_err(storage)?,
                Self::Postgres(store) => pg_read(&store.db, request, cancel).await,
            }
        })
    }

    fn commit(
        &self,
        request: CommitRecords,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<RecordsCommitted, RecordError>> {
        Box::pin(async move {
            check(&cancel)?;
            match self {
                Self::Sqlite(store) => store
                    .db
                    .run(move |db| Ok(sqlite_commit(db, request, cancel)))
                    .await
                    .map_err(storage)?,
                Self::Postgres(store) => pg_commit(&store.db, request, cancel).await,
            }
        })
    }
}
