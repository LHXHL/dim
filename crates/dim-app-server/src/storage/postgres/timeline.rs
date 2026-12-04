use super::{PostgresStorage, catalog, db_error, session, writer};
use crate::protocol::SessionOrigin;
use dim_agent_runtime::{
    AgentError, BoxFuture, BranchRecord, PublishCallback, QueryPage, QueryResult, QuerySpec,
    Result, SessionConfig, StoredBranch, StoredEvent, TimelineKey, TimelineReadScope,
    TimelineStore, TimelineTrace,
};
use dim_agent_types::{
    AgentEvent, BranchCreateAt, EventKind, ROOT_BRANCH_ID, RecoverySnapshot, SessionForkedData,
};
use futures_util::future::try_join_all;
use serde::{Serialize, de::DeserializeOwned};
use std::{ops::RangeInclusive, sync::Arc};
use tokio_postgres::{GenericClient, Row, Transaction};

pub struct PostgresTimelineStore {
    pub(in crate::storage) db: Arc<PostgresStorage>,
    pub(in crate::storage) sweep_files: Arc<tokio::sync::Notify>,
    writer: writer::Writer,
}
impl PostgresTimelineStore {
    pub fn new(db: Arc<PostgresStorage>) -> Arc<Self> {
        Arc::new(Self {
            writer: writer::Writer::start(db.clone()),
            db,
            sweep_files: Default::default(),
        })
    }
    pub async fn shutdown(&self) -> Result<()> {
        self.writer.shutdown().await
    }
}

pub(super) fn integer(value: u64) -> Result<i64> {
    i64::try_from(value)
        .map_err(|_| AgentError::Storage("Timeline sequence exceeds PostgreSQL range".into()))
}
fn encode(value: &impl Serialize) -> Result<Vec<u8>> {
    serde_json::to_vec(value).map_err(|e| AgentError::Storage(e.to_string()))
}
fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes)
        .map_err(|e| AgentError::Storage(format!("invalid stored Timeline JSON: {e}")))
}
pub(super) fn encode_id(id: &str) -> (bool, Vec<u8>) {
    if let Ok(uuid) = uuid::Uuid::parse_str(id)
        && uuid.hyphenated().to_string() == id
    {
        return (true, uuid.as_bytes().to_vec());
    }
    (false, id.as_bytes().to_vec())
}
fn decode_id(uuid: bool, bytes: &[u8]) -> Result<String> {
    if uuid {
        return uuid::Uuid::from_slice(bytes)
            .map(|id| id.to_string())
            .map_err(|_| AgentError::Storage("invalid stored binary event id".into()));
    }
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|_| AgentError::Storage("invalid stored historical event id".into()))
}
// This projection is shared by ranges, ambiguous-commit reconciliation and logical queries.
pub(super) const RECORDS: &str = "SELECT e.uuid_id,e.event_id,e.sequence,e.batch_end,e.created_at,e.tags,e.parent_call_id,e.trace,p.body FROM timeline_events e JOIN timeline_payloads p USING(session_id,branch_id,sequence)";
pub(super) fn record(row: &Row) -> Result<StoredEvent> {
    let text = |bytes: &[u8]| {
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| AgentError::Storage("invalid Timeline text".into()))
    };
    Ok(StoredEvent {
        event: Arc::new(AgentEvent {
            id: decode_id(row.get(0), row.get(1))?,
            sequence: row.get::<_, i64>(2) as u64,
            create_at: row.get::<_, i64>(4) as u64,
            tags: row.get::<_, Option<&[u8]>>(5).map(decode).transpose()?,
            parent_call_id: row.get::<_, Option<&[u8]>>(6).map(text).transpose()?,
            kind: decode(row.get(8))?,
        }),
        trace: row.get::<_, Option<&[u8]>>(7).map(decode).transpose()?,
        batch_end: row.get::<_, i64>(3) as u64,
    })
}
async fn range(
    client: &impl GenericClient,
    key: &TimelineKey,
    from: i64,
    through: i64,
) -> Result<Vec<StoredEvent>> {
    let sql = format!(
        "{RECORDS} WHERE e.session_id=$1 AND e.branch_id=$2 AND e.sequence BETWEEN $3 AND $4 ORDER BY e.sequence"
    );
    client
        .query(&sql, &[&key.session_id, &key.branch_id, &from, &through])
        .await
        .map_err(db_error)?
        .iter()
        .map(record)
        .collect()
}
pub(crate) async fn insert_root(tx: &Transaction<'_>, id: &str) -> Result<()> {
    tx.execute(
        "INSERT INTO timeline_branches(session_id,branch_id) VALUES($1,'main')",
        &[&id],
    )
    .await
    .map_err(db_error)?;
    Ok(())
}
// Appending, importing and forking all preserve the same event header, including query projections.
const EVENT_COLUMNS: &str = "branch_id, sequence, batch_end, event_id, uuid_id, kind, created_at,
    tags, parent_call_id, trace, context_render, context_state, request_id, turn_id, call_id,
    nested_call_id, input_id, submission_id, task_id, op_event_id, call_event_id, approval_id,
    request_event_id, source_call_id, source_operation_id, source_request_id,
    epoch, source_branch, source_sequence, is_activity, preview, default_branch";
static INSERT_EVENT: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    format!(
        "WITH header AS (INSERT INTO timeline_events(session_id,{EVENT_COLUMNS})
     VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,
             $21,$22,$23,$24,$25,$26,$27,$28,$29::text::numeric,$30::text::numeric,$31,$32,$33)
     RETURNING session_id,branch_id,sequence)
     INSERT INTO timeline_payloads SELECT session_id,branch_id,sequence,$34,$35 FROM header"
    )
});

// JSON numbers compare as integers or IEEE doubles in the query contract. For example, the
// shortest decimal spelling of a large integral double may round to a *different* integer.
// Preserve its exact integral value when comparing with an integer in a NUMERIC column.
pub(super) fn numeric_literal(number: &serde_json::Number) -> String {
    if number.is_f64()
        && let Some(value) = number.as_f64()
        && value.fract() == 0.0
    {
        format!("{value:.0}")
    } else {
        number.to_string()
    }
}

async fn insert_event(tx: &Transaction<'_>, key: &TimelineKey, r: &StoredEvent) -> Result<()> {
    let event = &r.event;
    let (uuid, id) = encode_id(&event.id);
    let payload = encode(&event.kind)?;
    let source: i16 = match event.kind {
        EventKind::InputMessage(_) => 1,
        EventKind::Thinking(_)
        | EventKind::Text(_)
        | EventKind::ModelContent(_)
        | EventKind::ToolUseStart(_)
        | EventKind::ToolUse(_) => 2,
        EventKind::ToolResult(_) | EventKind::ToolCompleted(_) => 3,
        _ => 0,
    };
    let core_id = |field| -> Result<Option<Vec<u8>>> {
        Ok(
            match dim_agent_runtime::event_property(event, &key.branch_id, field)? {
                dim_agent_runtime::QueryValue::Value {
                    value: serde_json::Value::String(s),
                } => Some(s.into_bytes()),
                _ => None,
            },
        )
    };
    let number_column = |field| -> Result<Option<String>> {
        Ok(
            match dim_agent_runtime::event_property(event, &key.branch_id, field)? {
                dim_agent_runtime::QueryValue::Value {
                    value: serde_json::Value::Number(n),
                } => Some(numeric_literal(&n)),
                _ => None,
            },
        )
    };
    let default = match &event.kind {
        EventKind::BranchDefault(d) => Some(d.branch.as_str()),
        EventKind::SessionForked(_) => Some(ROOT_BRANCH_ID),
        _ => None,
    };
    let sequence = integer(event.sequence)?;
    let (render, state) = event.context_flags();
    tx.execute(
        INSERT_EVENT.as_str(),
        &[
            &key.session_id,
            &key.branch_id,
            &sequence,
            &integer(r.batch_end)?,
            &id,
            &uuid,
            &event.kind.key(),
            &integer(event.create_at)?,
            &event.tags.as_ref().map(encode).transpose()?,
            &event.parent_call_id.as_deref().map(str::as_bytes),
            &r.trace.as_ref().map(encode).transpose()?,
            &render,
            &state,
            &core_id("data.request_id")?,
            &core_id("data.turn_id")?,
            &core_id("data.call_id")?,
            &core_id("data.call.id")?,
            &core_id("data.input_id")?,
            &core_id("data.submission_id")?,
            &core_id("data.task_id")?,
            &core_id("data.op_event_id")?,
            &core_id("data.call_event_id")?,
            &core_id("data.approval_id")?,
            &core_id("data.request_event_id")?,
            &core_id("data.source.call_id")?,
            &core_id("data.source.operation_id")?,
            &core_id("data.source.request_id")?,
            &core_id("data.epoch")?,
            &number_column("data.current.at.branch")?,
            &number_column("data.current.at.sequence")?,
            &super::super::catalog::activity(&event.kind),
            &catalog::event_preview(event),
            &default,
            &source,
            &payload,
        ],
    )
    .await
    .map_err(db_error)?;
    if let EventKind::BranchCreate(data) = &event.kind {
        let point = match data.at {
            BranchCreateAt::Create {} => sequence,
            BranchCreateAt::Sequence { sequence } => integer(sequence)?,
        };
        tx.execute("INSERT INTO timeline_branches(session_id,branch_id,parent,branch_point,create_anchor) VALUES($1,$2,$3,$4,$5)",&[&key.session_id,&data.branch,&key.branch_id,&point,&sequence]).await.map_err(db_error)?;
    }
    Ok(())
}

pub(crate) async fn append_batch(
    tx: &Transaction<'_>,
    key: &TimelineKey,
    events: &[StoredEvent],
) -> Result<()> {
    let row=tx.query_one("SELECT sequence FROM timeline_branches WHERE session_id=$1 AND branch_id=$2 FOR UPDATE",&[&key.session_id,&key.branch_id]).await.map_err(db_error)?;
    let head = row.get::<_, i64>(0) as u64;
    let Some(first) = events.first().map(|r| r.event.sequence) else {
        return Ok(());
    };
    let last = events.last().unwrap().event.sequence;
    // Importers can deliver multiple complete batches in one range. Never split a batch.
    let mut end = 0;
    for (expected, r) in (first..).zip(events) {
        if expected != r.event.sequence
            || first == 0
            || r.batch_end < expected
            || r.batch_end > last
            || (end >= expected && r.batch_end != end)
        {
            return Err(AgentError::Storage(
                "invalid Timeline batch interval".into(),
            ));
        }
        end = r.batch_end;
    }
    if first <= head {
        let committed = range(tx, key, integer(first)?, integer(last)?).await?;
        if committed.len() != events.len() || encode(&committed)? != encode(&events)? {
            return Err(AgentError::Storage(
                "conflicting replay of a committed Timeline batch".into(),
            ));
        }
        return Ok(());
    }
    if first != head + 1 {
        return Err(AgentError::Storage(
            "Timeline sequence is not contiguous".into(),
        ));
    }
    try_join_all(events.iter().map(|event| insert_event(tx, key, event))).await?;
    tx.execute(
        "UPDATE timeline_branches SET sequence=$3 WHERE session_id=$1 AND branch_id=$2",
        &[&key.session_id, &key.branch_id, &integer(last)?],
    )
    .await
    .map_err(db_error)?;
    catalog::after_append(tx, key, events).await
}

async fn batch_end_at(
    client: &impl GenericClient,
    key: &TimelineKey,
    sequence: u64,
) -> Result<u64> {
    if sequence == 0 {
        return Ok(0);
    }
    client.query_opt("SELECT batch_end FROM timeline_events WHERE session_id=$1 AND branch_id=$2 AND sequence=$3",&[&key.session_id,&key.branch_id,&integer(sequence)?]).await.map_err(db_error)?.map(|r|r.get::<_,i64>(0) as u64).ok_or_else(||AgentError::Storage(format!("Timeline has no sequence {sequence}")))
}
async fn check_end(client: &impl GenericClient, key: &TimelineKey, sequence: u64) -> Result<()> {
    if batch_end_at(client, key, sequence).await? != sequence {
        return Err(AgentError::InvalidInput(format!(
            "sequence {sequence} is inside an atomic batch"
        )));
    }
    Ok(())
}
pub(crate) async fn save_snapshot(
    tx: &Transaction<'_>,
    key: &TimelineKey,
    snapshot: &RecoverySnapshot,
) -> Result<()> {
    let (uuid, id) = encode_id(&snapshot.event_id);
    let saved=tx.execute("INSERT INTO timeline_snapshots(session_id,branch_id,sequence,interpreter,state) SELECT session_id,branch_id,sequence,$4,$5 FROM timeline_events WHERE session_id=$1 AND branch_id=$2 AND sequence=$3 AND uuid_id=$6 AND event_id=$7 ON CONFLICT(session_id,branch_id,interpreter,sequence) DO UPDATE SET state=EXCLUDED.state",&[&key.session_id,&key.branch_id,&integer(snapshot.sequence)?,&snapshot.interpreter,&snapshot.state.as_bytes(),&uuid,&id]).await.map_err(db_error)?;
    if saved != 1 {
        return Err(AgentError::Storage(
            "snapshot anchor is not the identified event".into(),
        ));
    }
    Ok(())
}
pub(crate) async fn fork_timeline(
    tx: &Transaction<'_>,
    source: &str,
    dest: &str,
    through: u64,
) -> Result<()> {
    let key = TimelineKey {
        session_id: source.into(),
        branch_id: ROOT_BRANCH_ID.into(),
    };
    let cut = integer(through)?;
    let head: i64 = tx
        .query_one(
            "SELECT sequence FROM timeline_branches WHERE session_id=$1 AND branch_id='main'",
            &[&source],
        )
        .await
        .map_err(db_error)?
        .get(0);
    if cut > head {
        return Err(AgentError::InvalidInput(
            "fork cut exceeds branch head".into(),
        ));
    }
    check_end(tx, &key, through).await?;
    for (table, cols) in [
        ("timeline_events", EVENT_COLUMNS),
        ("timeline_payloads", "branch_id,sequence,source,body"),
        ("timeline_snapshots", "branch_id,sequence,interpreter,state"),
    ] {
        tx.execute(&format!("INSERT INTO {table}(session_id,{cols}) SELECT $2,{cols} FROM {table} WHERE session_id=$1 AND branch_id='main' AND sequence<=$3"),&[&source,&dest,&cut]).await.map_err(db_error)?;
    }
    tx.execute("INSERT INTO timeline_branches(session_id,branch_id,parent,branch_point,create_anchor) SELECT $2,branch_id,parent,branch_point,create_anchor FROM timeline_branches WHERE session_id=$1 AND parent='main' AND create_anchor<=$3",&[&source,&dest,&cut]).await.map_err(db_error)?;
    if through > 0 {
        tx.execute(
            "UPDATE timeline_branches SET sequence=$2 WHERE session_id=$1 AND branch_id='main'",
            &[&dest, &cut],
        )
        .await
        .map_err(db_error)?;
        let next = through + 1;
        append_batch(
            tx,
            &TimelineKey {
                session_id: dest.into(),
                ..key
            },
            &[StoredEvent {
                event: Arc::new(AgentEvent {
                    id: uuid::Uuid::now_v7().to_string(),
                    sequence: next,
                    create_at: dim_agent_runtime::core::unix_millis(),
                    tags: None,
                    parent_call_id: None,
                    kind: EventKind::SessionForked(SessionForkedData {}),
                }),
                trace: None,
                batch_end: next,
            }],
        )
        .await?;
    }
    Ok(())
}

impl TimelineStore for PostgresTimelineStore {
    fn query<'a>(
        &'a self,
        scope: &'a TimelineReadScope,
        query: &'a QuerySpec,
        page: Option<&'a QueryPage>,
    ) -> BoxFuture<'a, Result<QueryResult>> {
        Box::pin(super::query::execute(&self.db, scope, query, page))
    }
    fn create_session<'a>(
        &'a self,
        id: &'a str,
        config: &'a SessionConfig,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let config =
                serde_json::to_string(config).map_err(|e| AgentError::Storage(e.to_string()))?;
            let mut client = self.db.client().await?;
            let tx = client.transaction().await.map_err(db_error)?;
            session::insert_session(&self.db, &tx, id, &config, None, SessionOrigin::Unknown)
                .await?;
            tx.commit().await.map_err(db_error)
        })
    }
    fn rollback_session<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.writer.release(id).await?;
            let mut client = self.db.client().await?;
            let tx = client.transaction().await.map_err(db_error)?;
            session::delete_session(&tx, id, false).await?;
            tx.commit().await.map_err(db_error)?;
            self.sweep_files.notify_one();
            Ok(())
        })
    }
    fn release_session<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(self.writer.release(id))
    }
    fn session_config<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Option<SessionConfig>>> {
        Box::pin(async move {
            self.db
                .client()
                .await?
                .query_opt(
                    "SELECT config FROM agent_sessions WHERE session_id=$1",
                    &[&id],
                )
                .await
                .map_err(db_error)?
                .map(|row| decode(row.get::<_, &str>(0).as_bytes()))
                .transpose()
        })
    }
    fn branches<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Vec<StoredBranch>>> {
        Box::pin(async move {
            let rows=self.db.client().await?.query("SELECT branch_id,parent,branch_point,create_anchor,sequence FROM timeline_branches WHERE session_id=$1",&[&id]).await.map_err(db_error)?;
            super::super::timeline::validate_directory(
                rows.iter()
                    .map(|r| {
                        let id: String = r.get(0);
                        let number = |n| r.get::<usize, Option<i64>>(n).map(|v| v as u64);
                        (
                            id.clone(),
                            StoredBranch {
                                info: BranchRecord {
                                    id,
                                    parent: r.get(1),
                                    branch_point: number(2),
                                    create_anchor: number(3),
                                },
                                sequence: r.get::<_, i64>(4) as u64,
                            },
                        )
                    })
                    .collect(),
            )
        })
    }
    fn head<'a>(&'a self, key: &'a TimelineKey) -> BoxFuture<'a, Result<u64>> {
        Box::pin(async move {
            Ok(self
                .db
                .client()
                .await?
                .query_one(
                    "SELECT sequence FROM timeline_branches WHERE session_id=$1 AND branch_id=$2",
                    &[&key.session_id, &key.branch_id],
                )
                .await
                .map_err(db_error)?
                .get::<_, i64>(0) as u64)
        })
    }
    fn append(
        &self,
        key: TimelineKey,
        events: Vec<StoredEvent>,
        publish: PublishCallback,
    ) -> Result<()> {
        self.writer.append(key, events, publish)
    }
    fn batch_end<'a>(&'a self, key: &'a TimelineKey, sequence: u64) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let client = self.db.client().await?;
            check_end(&**client, key, sequence).await
        })
    }
    fn batch_end_at<'a>(
        &'a self,
        key: &'a TimelineKey,
        sequence: u64,
    ) -> BoxFuture<'a, Result<u64>> {
        Box::pin(async move {
            let client = self.db.client().await?;
            batch_end_at(&**client, key, sequence).await
        })
    }
    fn read_segments<'a>(
        &'a self,
        session: &'a str,
        segments: Vec<(String, RangeInclusive<u64>)>,
    ) -> BoxFuture<'a, Result<Vec<Vec<StoredEvent>>>> {
        Box::pin(async move {
            let mut client = self.db.client().await?;
            let tx = client
                .build_transaction()
                .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
                .read_only(true)
                .start()
                .await
                .map_err(db_error)?;
            let mut result = Vec::with_capacity(segments.len());
            for (branch, interval) in segments {
                let key = TimelineKey {
                    session_id: session.into(),
                    branch_id: branch,
                };
                let head:i64=tx.query_one("SELECT sequence FROM timeline_branches WHERE session_id=$1 AND branch_id=$2",&[&session,&key.branch_id]).await.map_err(db_error)?.get(0);
                let end = (*interval.end()).min(head as u64);
                check_end(&*tx, &key, end).await?;
                result.push(
                    range(
                        &*tx,
                        &key,
                        integer((*interval.start()).min(i64::MAX as u64))?,
                        integer(end)?,
                    )
                    .await?,
                );
            }
            tx.commit().await.map_err(db_error)?;
            Ok(result)
        })
    }
    fn trace<'a>(
        &'a self,
        key: &'a TimelineKey,
        sequence: u64,
    ) -> BoxFuture<'a, Result<Option<TimelineTrace>>> {
        Box::pin(async move {
            let row=self.db.client().await?.query_opt("SELECT trace FROM timeline_events WHERE session_id=$1 AND branch_id=$2 AND sequence=$3",&[&key.session_id,&key.branch_id,&integer(sequence)?]).await.map_err(db_error)?;
            row.as_ref()
                .and_then(|row| row.get::<_, Option<&[u8]>>(0))
                .map(decode)
                .transpose()
        })
    }
    fn save_snapshot<'a>(
        &'a self,
        key: &'a TimelineKey,
        snapshot: RecoverySnapshot,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let mut client = self.db.client().await?;
            let tx = client.transaction().await.map_err(db_error)?;
            save_snapshot(&tx, key, &snapshot).await?;
            tx.commit().await.map_err(db_error)
        })
    }
    fn latest_snapshot<'a>(
        &'a self,
        key: &'a TimelineKey,
        through: u64,
        interpreter: &'a str,
    ) -> BoxFuture<'a, Result<Option<RecoverySnapshot>>> {
        Box::pin(async move {
            self.db.client().await?.query_opt("SELECT s.sequence,e.uuid_id,e.event_id,s.state FROM timeline_snapshots s JOIN timeline_events e USING(session_id,branch_id,sequence) WHERE s.session_id=$1 AND s.branch_id=$2 AND s.sequence<=$3 AND s.interpreter=$4 ORDER BY s.sequence DESC LIMIT 1",&[&key.session_id,&key.branch_id,&integer(through.min(i64::MAX as u64))?,&interpreter]).await.map_err(db_error)?.map(|r|Ok(RecoverySnapshot {sequence:r.get::<_,i64>(0) as u64,event_id:decode_id(r.get(1),r.get(2))?,interpreter:interpreter.into(),state:String::from_utf8(r.get(3)).map_err(|_|AgentError::Storage("invalid snapshot state".into()))?})).transpose()
        })
    }
}
