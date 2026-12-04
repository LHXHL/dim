//! PostgreSQL projections for the Session picker and revisioned titles.
use super::{PostgresStorage, db_error};
use crate::{
    protocol::{Catalog, SessionInfo, SessionOrigin, SessionSummary, WorkspaceSummary, Workspaces},
    storage::{
        MetadataError, SessionMetadata, Title, TitleSource,
        catalog::{CatalogWindow, activity, input_preview},
    },
};
use dim_agent_runtime::{AgentError, Result, StoredEvent, TimelineKey};
use dim_agent_types::{AgentEvent, EventKind, ModelId, ROOT_BRANCH_ID};
use tokio_postgres::{Row, Transaction, types::ToSql};
use tokio_util::sync::CancellationToken;

pub(crate) async fn create(
    tx: &Transaction<'_>,
    session: &str,
    config: &serde_json::Value,
) -> Result<()> {
    let cwd = config["cwd"]
        .as_str()
        .ok_or_else(|| AgentError::Storage("missing Session cwd".into()))?;
    let (provider, model) = model_fields(config);
    tx.execute(
        "INSERT INTO session_catalog (session_id, updated_at_ms, cwd, model_provider_id, model_id) \
         SELECT session_id, created_at_ms, $2, $3, $4 FROM agent_sessions WHERE session_id=$1",
        &[&session, &cwd, &provider, &model],
    )
    .await
    .map_err(db_error)?;
    Ok(())
}

fn model_fields(config: &serde_json::Value) -> (Option<&[u8]>, Option<&[u8]>) {
    let model = &config["model"];
    (
        model["providerId"].as_str().map(str::as_bytes),
        model["modelId"].as_str().map(str::as_bytes),
    )
}

// Match v57's visibility rule for malformed imported models. PostgreSQL JSON
// extraction rejects an escaped NUL even in an unrelated configuration field.
// Decode the original wire in Rust and leave a missing string SQL NULL.
pub(super) async fn import_models(tx: &Transaction<'_>) -> Result<()> {
    let query = tx.prepare("SELECT c.session_id, s.config FROM session_catalog c JOIN agent_sessions s ON s.session_id=c.session_id COLLATE \"default\" ORDER BY c.session_id").await.map_err(db_error)?;
    let cursor = tx.bind(&query, &[]).await.map_err(db_error)?;
    let update = tx
        .prepare("UPDATE session_catalog SET model_provider_id=$2, model_id=$3 WHERE session_id=$1")
        .await
        .map_err(db_error)?;
    loop {
        let rows = tx.query_portal(&cursor, 128).await.map_err(db_error)?;
        if rows.is_empty() {
            break;
        }
        for row in rows {
            let config = serde_json::from_str(row.get(1)).unwrap_or(serde_json::Value::Null);
            let (provider, model) = model_fields(&config);
            tx.execute(&update, &[&row.get::<_, &str>(0), &provider, &model])
                .await
                .map_err(db_error)?;
        }
    }
    Ok(())
}

pub(super) fn event_preview(event: &AgentEvent) -> Option<Vec<u8>> {
    match &event.kind {
        EventKind::InputMessage(input) => input_preview(input).map(String::into_bytes),
        _ => None,
    }
}

async fn refresh_activity(tx: &Transaction<'_>, session: &str, branch: &str) -> Result<()> {
    tx.execute(
        "UPDATE session_catalog SET updated_at_ms=COALESCE(\
            (SELECT created_at FROM timeline_events WHERE session_id=$1 AND branch_id=$2 AND is_activity \
             ORDER BY sequence DESC LIMIT 1), \
            (SELECT created_at FROM timeline_events WHERE session_id=$1 AND branch_id=$2 AND $2<>'main' \
             ORDER BY sequence LIMIT 1), \
            (SELECT created_at_ms FROM agent_sessions WHERE session_id=$1)) WHERE session_id=$1",
        &[&session, &branch],
    ).await.map_err(db_error)?;
    Ok(())
}

async fn refresh_preview(tx: &Transaction<'_>, session: &str) -> Result<()> {
    tx.execute(
        "UPDATE session_catalog SET preview=(\
            SELECT preview FROM timeline_events WHERE session_id=$1 AND branch_id='main' \
            AND kind='input/message' AND is_activity AND sequence<=(\
                SELECT batch_end FROM timeline_events WHERE session_id=$1 AND branch_id='main' \
                AND sequence<=256 ORDER BY sequence DESC LIMIT 1) ORDER BY sequence LIMIT 1) \
         WHERE session_id=$1 AND preview IS NULL",
        &[&session],
    )
    .await
    .map_err(db_error)?;
    Ok(())
}

pub(crate) async fn refresh(tx: &Transaction<'_>, session: &str, default: &str) -> Result<()> {
    refresh_activity(tx, session, default).await?;
    refresh_preview(tx, session).await
}

pub(super) async fn after_append(
    tx: &Transaction<'_>,
    key: &TimelineKey,
    events: &[StoredEvent],
) -> Result<()> {
    let moved = events.iter().any(|r| {
        matches!(
            r.event.kind,
            EventKind::BranchDefault(_) | EventKind::SessionForked(_)
        )
    });
    let last_activity = events.iter().rev().find(|r| activity(&r.event.kind));
    let opening =
        key.branch_id != ROOT_BRANCH_ID && events.first().is_some_and(|r| r.event.sequence == 1);
    if moved || last_activity.is_some() || opening {
        let default: String = tx.query_one(
            "SELECT COALESCE((SELECT default_branch FROM timeline_events WHERE session_id=$1 AND branch_id='main' \
             AND default_branch IS NOT NULL ORDER BY sequence DESC LIMIT 1), 'main')", &[&key.session_id],
        ).await.map_err(db_error)?.get(0);
        if moved || (opening && key.branch_id == default) {
            refresh_activity(tx, &key.session_id, &default).await?;
        } else if key.branch_id == default
            && let Some(last) = last_activity
        {
            let time = i64::try_from(last.event.create_at)
                .map_err(|_| AgentError::Storage("catalog timestamp overflow".into()))?;
            tx.execute(
                "UPDATE session_catalog SET updated_at_ms=$2 WHERE session_id=$1",
                &[&key.session_id, &time],
            )
            .await
            .map_err(db_error)?;
        }
    }
    if key.branch_id == ROOT_BRANCH_ID
        && events.first().is_some_and(|r| r.event.sequence <= 256)
        && events.iter().any(
            |r| matches!(&r.event.kind, EventKind::InputMessage(input) if input.user.is_some()),
        )
    {
        refresh_preview(tx, &key.session_id).await?;
    }
    Ok(())
}

fn number(row: &Row, column: usize) -> Result<u64> {
    let value = row.try_get::<_, i64>(column).map_err(db_error)?;
    u64::try_from(value).map_err(|_| AgentError::Storage("negative Session catalog value".into()))
}

fn catalog_text(row: &Row, column: usize) -> Result<Option<String>> {
    let bytes: Option<Vec<u8>> = row.try_get(column).map_err(db_error)?;
    bytes
        .map(String::from_utf8)
        .transpose()
        .map_err(|_| AgentError::Storage("invalid UTF-8 in Session catalog".into()))
}

fn decode_metadata(row: &Row, column: usize) -> Result<SessionMetadata> {
    let revision = number(row, column)?;
    let text = catalog_text(row, column + 1)?;
    let title = match text {
        Some(text) => {
            let source = TitleSource::from_stored(row.try_get(column + 2).map_err(db_error)?)
                .ok_or_else(|| AgentError::Storage("invalid stored title source".into()))?;
            Some(Title { text, source })
        }
        None => None,
    };
    Ok(SessionMetadata { revision, title })
}

// The same valid model strings qualify a row for both a catalog page and the
// workspace counts. A malformed persisted config is skipped before pagination.
const DECODABLE: &str = "c.model_provider_id IS NOT NULL AND c.model_id IS NOT NULL";

fn summary(row: &Row, id: String, updated_at: u64) -> Result<SessionSummary> {
    Ok(SessionSummary {
        session: SessionInfo {
            session_id: id,
            cwd: row.try_get(1).map_err(db_error)?,
            created_at: number(row, 2)?,
            sequence: number(row, 3)?,
            agent_id: Some(row.try_get(4).map_err(db_error)?),
            title: Some(decode_metadata(row, 5)?.into()),
            model: ModelId {
                provider_id: String::from_utf8(row.try_get(10).map_err(db_error)?)
                    .map_err(|_| AgentError::Storage("invalid stored model provider ID".into()))?,
                model_id: String::from_utf8(row.try_get(11).map_err(db_error)?)
                    .map_err(|_| AgentError::Storage("invalid stored model ID".into()))?,
            },
            origin: Some(
                SessionOrigin::from_stored(row.try_get(12).map_err(db_error)?)
                    .ok_or_else(|| AgentError::Storage("invalid stored Session origin".into()))?,
            ),
            parent_session_id: row.try_get(13).map_err(db_error)?,
            running: false,
            attached_clients: 0,
        },
        updated_at,
        preview: catalog_text(row, 8)?,
        closed: false,
        attention: None,
        source_cwd: None,
    })
}

pub(in crate::storage) struct Visibility<'a> {
    pub version: u32,
    pub hosts: &'a [String],
    pub closed: &'a [String],
}

impl PostgresStorage {
    pub(in crate::storage) async fn catalog_updated_at(
        &self,
        session: &str,
    ) -> Result<Option<u64>> {
        self.client()
            .await?
            .query_opt(
                "SELECT updated_at_ms FROM session_catalog WHERE session_id=$1",
                &[&session],
            )
            .await
            .map_err(db_error)?
            .map(|row| number(&row, 0))
            .transpose()
    }

    // A cancel request uses a separate connection. Retire the interrupted
    // checkout so a delayed cancellation can never reach a later operation.
    pub(super) async fn query_cancellable(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
        cancel: CancellationToken,
    ) -> Result<Vec<Row>> {
        let cancelled = || AgentError::Cancelled("storage read".into());
        let client = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(cancelled()),
            client = self.client() => client?,
        };
        tokio::select! {
            biased;
            rows = client.query(sql, params) => return rows.map_err(db_error),
            _ = cancel.cancelled() => {}
        }
        let client = deadpool_postgres::Object::take(client);
        // Dropping the query future stops unsent protocol steps. A Sync behind
        // any step already sent settles after it, even if cancellation raced
        // the start of execution on the server's separate connection.
        let settled = client.batch_execute("");
        tokio::pin!(settled);
        loop {
            self.cancel(client.cancel_token()).await?;
            if tokio::time::timeout(std::time::Duration::from_secs(1), &mut settled)
                .await
                .is_ok()
            {
                return Err(cancelled());
            }
        }
    }

    pub(in crate::storage) async fn catalog(
        &self,
        request: Catalog,
        agent: Option<String>,
        visibility: Visibility<'_>,
        cursor: Option<(u64, String)>,
        cancel: CancellationToken,
    ) -> Result<CatalogWindow> {
        let Visibility {
            version,
            hosts,
            closed,
        } = visibility;
        let acp_history = request.with_acp_sessions && request.with_acp_history;
        let cwds = request.cwd.map(Workspaces::into_vec);
        let ids = request.session_ids.map(|ids| ids.into_vec());
        let query = request.query.map(|text| text.to_lowercase().into_bytes());
        let (time, id) = cursor.map(|(time, id)| (time as i64, id)).unzip();
        let limit = request.limit.map(|limit| (limit + 1) as i64);
        // Directory order uses C, while the Session primary keys use the
        // database collation. Matching the latter on joins permits index seeks.
        let sql = format!(
            "SELECT c.session_id, c.cwd, s.created_at_ms, b.sequence, o.agent_id, \
            COALESCE(m.revision,0), m.title, m.title_source, c.preview, c.updated_at_ms, \
            c.model_provider_id, c.model_id, s.origin, s.leader_session_id \
            FROM session_catalog c JOIN agent_sessions s ON s.session_id=c.session_id COLLATE \"default\" \
            JOIN session_owners o ON o.session_id=s.session_id JOIN timeline_branches b ON b.session_id=s.session_id \
            LEFT JOIN session_metadata m ON m.session_id=s.session_id WHERE b.branch_id='main' \
            AND {DECODABLE} AND o.protocol_version<=$1 AND o.agent_id=ANY($2) \
            AND (c.session_id<>ALL($3) OR ($4 AND s.origin='acp')) \
            AND (NOT $5 OR c.preview IS NOT NULL OR ($4 AND s.origin='acp')) \
            AND ($6 OR s.origin<>'internal') AND ($7 OR s.origin<>'acp') AND ($8 OR s.origin<>'automation') \
            AND ($9::text IS NULL OR o.agent_id=$9) AND ($10::text[] IS NULL OR c.cwd=ANY($10)) \
            AND ($11::text[] IS NULL OR c.session_id=ANY($11)) \
            AND ($12::bytea IS NULL OR position($12 IN dim_catalog_fold(c.preview))>0 \
                OR position($12 IN dim_catalog_fold(m.title))>0 \
                OR EXISTS (SELECT FROM unnest(ARRAY[convert_to(c.session_id,'UTF8'), convert_to(c.cwd,'UTF8'), \
                    c.model_provider_id,c.model_id]) field WHERE position($12 IN dim_catalog_fold(field))>0)) \
            AND ($13::bigint IS NULL OR (-c.updated_at_ms,c.session_id)>(-$13,$14)) \
            ORDER BY -c.updated_at_ms, c.session_id LIMIT $15"
        );
        let rows = self
            .query_cancellable(
                &sql,
                &[
                    &(version as i32),
                    &hosts,
                    &closed,
                    &acp_history,
                    &request.with_preview,
                    &request.with_internal,
                    &request.with_acp_sessions,
                    &request.with_automation_sessions,
                    &agent,
                    &cwds,
                    &ids,
                    &query,
                    &time,
                    &id,
                    &limit,
                ],
                cancel,
            )
            .await?;
        let mut window = CatalogWindow {
            sessions: Vec::new(),
            fetched: rows.len(),
            last: None,
        };
        for row in rows {
            let id: String = row.try_get(0).map_err(db_error)?;
            let time = number(&row, 9)?;
            window.last = Some((time, id.clone()));
            match summary(&row, id, time) {
                Ok(summary) => window.sessions.push(summary),
                Err(error) => tracing::error!(%error, "Invalid Session catalog row"),
            }
        }
        Ok(window)
    }

    pub(in crate::storage) async fn workspace_summaries(
        &self,
        cwds: Option<Workspaces>,
        visibility: Visibility<'_>,
        cancel: CancellationToken,
    ) -> Result<Vec<WorkspaceSummary>> {
        let Visibility {
            version,
            hosts,
            closed,
        } = visibility;
        let sql = format!(
            "SELECT c.cwd, count(*), count(*) FILTER (WHERE s.origin<>'acp'), \
            min(s.created_at_ms), max(c.updated_at_ms) FROM session_catalog c \
            JOIN agent_sessions s ON s.session_id=c.session_id COLLATE \"default\" JOIN session_owners o ON o.session_id=s.session_id \
            WHERE {DECODABLE} AND o.protocol_version<=$1 AND o.agent_id=ANY($2) \
            AND c.session_id<>ALL($3) AND s.origin<>'internal' AND ($4::text[] IS NULL OR c.cwd=ANY($4)) \
            GROUP BY c.cwd ORDER BY max(c.updated_at_ms) DESC, c.cwd"
        );
        self.query_cancellable(
            &sql,
            &[
                &(version as i32),
                &hosts,
                &closed,
                &cwds.map(Workspaces::into_vec),
            ],
            cancel,
        )
        .await?
        .into_iter()
        .map(|row| {
            Ok(WorkspaceSummary {
                cwd: row.try_get(0).map_err(db_error)?,
                session_count: number(&row, 1)?,
                non_acp_session_count: number(&row, 2)?,
                created_at: number(&row, 3)?,
                latest_updated_at: number(&row, 4)?,
            })
        })
        .collect()
    }

    pub(in crate::storage) async fn metadata(
        &self,
        session: &str,
    ) -> std::result::Result<SessionMetadata, MetadataError> {
        let row = self
            .client()
            .await?
            .query_opt(
                "SELECT COALESCE(m.revision,0),m.title,m.title_source FROM agent_sessions s \
             LEFT JOIN session_metadata m USING(session_id) WHERE s.session_id=$1",
                &[&session],
            )
            .await
            .map_err(db_error)?
            .ok_or(MetadataError::NotFound)?;
        Ok(decode_metadata(&row, 0)?)
    }

    /// A missing metadata row represents revision zero. Lock the parent for
    /// the statement so concurrent deletion and the very first write agree.
    pub(in crate::storage) async fn set_title(
        &self,
        session: &str,
        expected: u64,
        title: Option<&Title>,
    ) -> std::result::Result<u64, MetadataError> {
        let expected = i64::try_from(expected).ok();
        let text = title.map(|t| t.text.as_bytes());
        let source = title.map(|t| t.source.as_str());
        let row = self.client().await?.query_opt(
            "WITH stored AS (SELECT session_id FROM agent_sessions WHERE session_id=$1 FOR KEY SHARE), \
             written AS (INSERT INTO session_metadata AS m (session_id,revision,title,title_source) \
                SELECT session_id, $2::bigint+1, $3, $4 FROM stored WHERE $2=0 OR EXISTS \
                (SELECT FROM session_metadata WHERE session_id=$1 AND revision=$2) \
                ON CONFLICT(session_id) DO UPDATE SET revision=EXCLUDED.revision,title=EXCLUDED.title, \
                title_source=EXCLUDED.title_source WHERE m.revision=$2 RETURNING revision) \
             SELECT (SELECT revision FROM written) FROM stored",
            &[&session, &expected, &text, &source],
        ).await.map_err(db_error)?.ok_or(MetadataError::NotFound)?;
        row.get::<_, Option<i64>>(0)
            .map(|r| r as u64)
            .ok_or(MetadataError::Conflict)
    }
}
