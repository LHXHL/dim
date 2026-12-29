use super::{PostgresStorage, db_error};
use crate::{
    protocol::{Catalog, SessionInfo, SessionOrigin, SessionSummary, WorkspaceSummary, Workspaces},
    storage::{
        MetadataError, SessionMetadata, Title, TitleSource,
        catalog::{
            CatalogWindow, RootBranchFacts, ThreadReferenceTarget, activity, input_preview,
            needs_failed_children_check, partition_branch_directories, summarize_branches,
        },
    },
};
use dim_agent_runtime::{AgentError, BranchRecord, Result, StoredBranch, StoredEvent, TimelineKey};
use dim_agent_types::{AgentEvent, EventKind, ModelId, ROOT_BRANCH_ID};
use std::collections::{BTreeMap, HashMap, HashSet};
use tokio_postgres::{Row, Transaction, types::ToSql};
use tokio_util::sync::CancellationToken;

pub const THREAD_TARGET_DEFAULT_SQL: &str = "WITH probes AS MATERIALIZED (\
     SELECT t.session_id, \
         (SELECT e.sequence FROM timeline_events e \
          WHERE e.session_id = t.session_id AND e.branch_id = 'main' \
            AND e.kind = 'branch/default' \
          ORDER BY e.sequence DESC LIMIT 1) AS default_seq, \
         (SELECT e.sequence FROM timeline_events e \
          WHERE e.session_id = t.session_id AND e.branch_id = 'main' \
            AND e.kind = 'session/forked' \
          ORDER BY e.sequence DESC LIMIT 1) AS forked_seq \
     FROM unnest($1::text[]) AS t(session_id)) \
     SELECT p.session_id, \
         (SELECT e.default_branch FROM timeline_events e \
          WHERE e.session_id = p.session_id AND e.branch_id = 'main' \
            AND e.sequence = p.default_seq) AS default_branch \
     FROM probes p \
     WHERE p.default_seq IS NOT NULL \
       AND (p.forked_seq IS NULL OR p.default_seq > p.forked_seq)";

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

const DECODABLE: &str = "c.model_provider_id IS NOT NULL AND c.model_id IS NOT NULL";
const THREAD_TARGET_CANCEL_RETRY_INTERVAL: std::time::Duration =
    std::time::Duration::from_millis(500);
const THREAD_TARGET_CANCEL_SETTLE_BUDGET: std::time::Duration = std::time::Duration::from_secs(3);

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
            archived_at: match row.try_get::<_, Option<i64>>(14).map_err(db_error)? {
                Some(value) if value >= 0 => Some(value as u64),
                Some(_) => return Err(AgentError::Storage("negative archived timestamp".into())),
                None => None,
            },
            running: false,
            attached_clients: 0,
        },
        updated_at,
        preview: catalog_text(row, 8)?,
        closed: false,
        attention: None,
        source_cwd: None,
        branches: None,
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

    pub(in crate::storage) async fn thread_reference_targets(
        &self,
        session_ids: &[String],
        version: u32,
        hosts: &[String],
        live_ids: &HashSet<String>,
        cancel: CancellationToken,
    ) -> Result<HashMap<String, ThreadReferenceTarget>> {
        self.thread_reference_targets_inner(
            session_ids,
            version,
            hosts,
            live_ids,
            cancel,
            #[cfg(feature = "testing")]
            None,
        )
        .await
    }

    #[cfg(feature = "testing")]
    pub async fn thread_reference_targets_with_sql_log(
        &self,
        session_ids: &[String],
        version: u32,
        hosts: &[String],
        live_ids: &HashSet<String>,
        cancel: CancellationToken,
    ) -> Result<(HashMap<String, ThreadReferenceTarget>, Vec<String>)> {
        let mut sql_log = Vec::new();
        let targets = self
            .thread_reference_targets_inner(
                session_ids,
                version,
                hosts,
                live_ids,
                cancel,
                Some(&mut sql_log),
            )
            .await?;
        Ok((targets, sql_log))
    }

    async fn thread_reference_targets_inner(
        &self,
        session_ids: &[String],
        version: u32,
        hosts: &[String],
        live_ids: &HashSet<String>,
        cancel: CancellationToken,
        #[cfg(feature = "testing")] mut sql_log: Option<&mut Vec<String>>,
    ) -> Result<HashMap<String, ThreadReferenceTarget>> {
        if session_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let cancelled = || AgentError::Cancelled("storage read".into());
        let mut client = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(cancelled()),
            client = self.client() => client?,
        };
        let cancel_token = client.cancel_token();
        let read = async {
            let tx = client
                .build_transaction()
                .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
                .read_only(true)
                .start()
                .await
                .map_err(db_error)?;
            let sql = format!(
                "SELECT c.session_id, c.cwd, s.origin, \
                        COALESCE(m.revision,0), m.title, m.title_source, c.preview \
                 FROM session_catalog c \
                 JOIN agent_sessions s ON s.session_id=c.session_id COLLATE \"default\" \
                 JOIN session_owners o ON o.session_id=s.session_id \
                 LEFT JOIN session_metadata m ON m.session_id=s.session_id \
                 WHERE c.session_id=ANY($1) AND {DECODABLE} \
                   AND o.protocol_version<=$2 AND o.agent_id=ANY($3)"
            );
            #[cfg(feature = "testing")]
            if let Some(log) = sql_log.as_deref_mut() {
                log.push(sql.clone());
            }
            let rows = tx
                .query(&sql, &[&session_ids, &(version as i32), &hosts])
                .await
                .map_err(db_error)?;
            let mut targets = HashMap::with_capacity(rows.len());
            for row in rows {
                let id: String = row.try_get(0).map_err(db_error)?;
                let parsed = (|| -> Result<ThreadReferenceTarget> {
                    let origin = SessionOrigin::from_stored(row.try_get(2).map_err(db_error)?)
                        .ok_or_else(|| {
                            AgentError::Storage("invalid stored Session origin".into())
                        })?;
                    let title = decode_metadata(&row, 3)?.title.map(|title| title.text);
                    Ok(ThreadReferenceTarget {
                        session_id: id.clone(),
                        cwd: row.try_get(1).map_err(db_error)?,
                        origin,
                        title,
                        preview: catalog_text(&row, 6)?,
                        default_branch_id: ROOT_BRANCH_ID.to_owned(),
                        as_of: 0,
                    })
                })();
                match parsed {
                    Ok(target) => {
                        targets.insert(id, target);
                    }
                    Err(error) => {
                        tracing::error!(session_id = %id, %error, "Invalid thread reference metadata row");
                    }
                }
            }

            let unloaded_ids: Vec<String> = targets
                .keys()
                .filter(|id| !live_ids.contains(*id))
                .cloned()
                .collect();
            if !unloaded_ids.is_empty() {
                let branches_sql = "SELECT session_id, branch_id, sequence \
                     FROM timeline_branches \
                     WHERE session_id=ANY($1)";
                #[cfg(feature = "testing")]
                if let Some(log) = sql_log.as_deref_mut() {
                    log.push(branches_sql.to_owned());
                }
                let branch_rows = tx
                    .query(branches_sql, &[&unloaded_ids])
                    .await
                    .map_err(db_error)?;
                let mut branches_by_session: HashMap<String, HashMap<String, u64>> =
                    HashMap::with_capacity(unloaded_ids.len());
                for row in branch_rows {
                    let session_id: String = row.try_get(0).map_err(db_error)?;
                    let branch_id: String = row.try_get(1).map_err(db_error)?;
                    let sequence = number(&row, 2)?;
                    branches_by_session
                        .entry(session_id)
                        .or_default()
                        .insert(branch_id, sequence);
                }

                let mut multi_ids = Vec::new();
                for id in &unloaded_ids {
                    if branches_by_session.get(id).is_some_and(|branches| {
                        branches.len() > 1 && branches.contains_key(ROOT_BRANCH_ID)
                    }) {
                        multi_ids.push(id.clone());
                    }
                }
                let mut default_by_session: HashMap<String, String> = HashMap::new();
                if !multi_ids.is_empty() {
                    #[cfg(feature = "testing")]
                    if let Some(log) = sql_log.as_deref_mut() {
                        log.push(THREAD_TARGET_DEFAULT_SQL.to_owned());
                    }
                    let default_rows = tx
                        .query(THREAD_TARGET_DEFAULT_SQL, &[&multi_ids])
                        .await
                        .map_err(db_error)?;
                    for row in default_rows {
                        let session_id: String = row.try_get(0).map_err(db_error)?;
                        if let Some(branch) =
                            row.try_get::<_, Option<String>>(1).map_err(db_error)?
                        {
                            default_by_session.insert(session_id, branch);
                        }
                    }
                }

                for id in unloaded_ids {
                    let Some(branches) = branches_by_session.remove(&id) else {
                        targets.remove(&id);
                        continue;
                    };
                    let Some(&main_sequence) = branches.get(ROOT_BRANCH_ID) else {
                        targets.remove(&id);
                        continue;
                    };
                    let (default_branch_id, as_of) = default_by_session
                        .remove(&id)
                        .and_then(|branch| {
                            branches
                                .get(&branch)
                                .copied()
                                .filter(|&head| branch == ROOT_BRANCH_ID || head > 0)
                                .map(|head| (branch, head))
                        })
                        .unwrap_or_else(|| (ROOT_BRANCH_ID.to_owned(), main_sequence));
                    if let Some(target) = targets.get_mut(&id) {
                        target.default_branch_id = default_branch_id;
                        target.as_of = as_of;
                    }
                }
            }
            tx.commit().await.map_err(db_error)?;
            Ok(targets)
        };
        tokio::select! {
            biased;
            result = read => return result,
            _ = cancel.cancelled() => {}
        }
        let client = deadpool_postgres::Object::take(client);
        {
            let settled = client.batch_execute("");
            tokio::pin!(settled);
            let deadline = tokio::time::Instant::now() + THREAD_TARGET_CANCEL_SETTLE_BUDGET;
            while let Some(remaining) = deadline.checked_duration_since(tokio::time::Instant::now())
            {
                if remaining.is_zero() {
                    break;
                }
                let _ = tokio::time::timeout(remaining, self.cancel(cancel_token.clone())).await;
                let Some(wait) = deadline
                    .checked_duration_since(tokio::time::Instant::now())
                    .map(|left| left.min(THREAD_TARGET_CANCEL_RETRY_INTERVAL))
                    .filter(|wait| !wait.is_zero())
                else {
                    break;
                };
                if tokio::time::timeout(wait, &mut settled).await.is_ok() {
                    break;
                }
            }
        }
        drop(client);
        Err(cancelled())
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
        let archived_clause = match request.archived.unwrap_or_default() {
            crate::protocol::ArchivedFilter::Exclude => " AND s.archived_at_ms IS NULL",
            crate::protocol::ArchivedFilter::Include => "",
            crate::protocol::ArchivedFilter::Only => " AND s.archived_at_ms IS NOT NULL",
        };
        let hosts = (!hosts.is_empty()).then_some(hosts);
        let sql = format!(
            "SELECT c.session_id, c.cwd, s.created_at_ms, b.sequence, o.agent_id, \
            COALESCE(m.revision,0), m.title, m.title_source, c.preview, c.updated_at_ms, \
            c.model_provider_id, c.model_id, s.origin, s.leader_session_id, s.archived_at_ms \
            FROM session_catalog c JOIN agent_sessions s ON s.session_id=c.session_id COLLATE \"default\" \
            JOIN session_owners o ON o.session_id=s.session_id JOIN timeline_branches b ON b.session_id=s.session_id \
            LEFT JOIN session_metadata m ON m.session_id=s.session_id WHERE b.branch_id='main' \
            AND {DECODABLE} AND o.protocol_version<=$1 AND ($2::text[] IS NULL OR o.agent_id=ANY($2)) \
            AND (c.session_id<>ALL($3) OR ($4 AND s.origin='acp')) \
            AND (NOT $5 OR c.preview IS NOT NULL OR ($4 AND s.origin='acp')) \
            AND ($6 OR s.origin<>'internal') AND ($7 OR s.origin<>'acp') AND ($8 OR s.origin<>'automation'){archived_clause} \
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

    pub(in crate::storage) async fn attach_branch_summaries(
        &self,
        sessions: &mut [SessionSummary],
        cancel: CancellationToken,
    ) -> Result<()> {
        let session_ids: Vec<String> = sessions
            .iter()
            .map(|summary| summary.session.session_id.clone())
            .collect();
        if session_ids.is_empty() {
            return Ok(());
        }
        let rows = self
            .query_cancellable(
                "SELECT b.session_id, b.branch_id, b.parent, b.branch_point, b.create_anchor, \
                 b.sequence, b.title IS NOT NULL, \
                 CASE WHEN b.branch_id = 'main' THEN FALSE ELSE EXISTS(\
                     SELECT 1 FROM timeline_events e \
                     WHERE e.session_id = b.session_id AND e.branch_id = b.branch_id \
                     AND e.kind = 'branch/end'\
                 ) END \
                 FROM timeline_branches b \
                 WHERE b.session_id = ANY($1)",
                &[&session_ids],
                cancel.clone(),
            )
            .await?;
        let mut grouped: HashMap<String, (BTreeMap<String, StoredBranch>, HashSet<String>)> =
            HashMap::with_capacity(session_ids.len());
        let mut corrupt = HashSet::new();
        for row in rows {
            let session_id: String = row.try_get(0).map_err(db_error)?;
            if corrupt.contains(&session_id) {
                continue;
            }
            let branch_id: String = row.try_get(1).map_err(db_error)?;
            let parent: Option<String> = row.try_get(2).map_err(db_error)?;
            let branch_point = match row.try_get::<_, Option<i64>>(3).map_err(db_error)? {
                Some(value) => match u64::try_from(value) {
                    Ok(value) => Some(value),
                    Err(_) => {
                        corrupt.insert(session_id);
                        continue;
                    }
                },
                None => None,
            };
            let create_anchor = match row.try_get::<_, Option<i64>>(4).map_err(db_error)? {
                Some(value) => match u64::try_from(value) {
                    Ok(value) => Some(value),
                    Err(_) => {
                        corrupt.insert(session_id);
                        continue;
                    }
                },
                None => None,
            };
            let sequence = match number(&row, 5) {
                Ok(sequence) => sequence,
                Err(_) => {
                    corrupt.insert(session_id);
                    continue;
                }
            };
            let has_title: bool = row.try_get(6).map_err(db_error)?;
            let has_end: bool = row.try_get(7).map_err(db_error)?;
            let entry = grouped.entry(session_id).or_default();
            if has_end {
                entry.1.insert(branch_id.clone());
            }
            entry.0.insert(
                branch_id.clone(),
                StoredBranch {
                    info: BranchRecord {
                        id: branch_id,
                        parent,
                        branch_point,
                        create_anchor,
                        title: has_title.then(String::new),
                    },
                    sequence,
                },
            );
        }

        for session_id in &corrupt {
            tracing::warn!(session_id = %session_id, "Branch summary unavailable for catalog row");
        }
        let (mut resolved, multi) =
            partition_branch_directories(session_ids.iter().map(String::as_str), grouped, &corrupt);

        if !multi.is_empty() {
            let multi_ids: Vec<String> = multi.keys().cloned().collect();
            let mut facts: HashMap<String, RootBranchFacts> = multi_ids
                .iter()
                .map(|id| (id.clone(), RootBranchFacts::default()))
                .collect();
            let default_rows = self
                .query_cancellable(
                    "SELECT DISTINCT ON (session_id) session_id, kind, default_branch \
                     FROM timeline_events \
                     WHERE session_id = ANY($1) AND branch_id = 'main' \
                     AND kind IN ('branch/default', 'session/forked') \
                     ORDER BY session_id, sequence DESC",
                    &[&multi_ids],
                    cancel.clone(),
                )
                .await?;
            for row in default_rows {
                let session_id: String = row.try_get(0).map_err(db_error)?;
                let kind: String = row.try_get(1).map_err(db_error)?;
                let default_branch: Option<String> = row.try_get(2).map_err(db_error)?;
                if let Some(entry) = facts.get_mut(&session_id) {
                    if kind == "branch/default" {
                        if let Some(branch) = default_branch {
                            entry.default_branch = Some(branch);
                        } else {
                            entry.default_corrupt = true;
                        }
                    } else if kind == "session/forked" {
                        entry.default_branch = None;
                    }
                }
            }

            let zero_seq_ids: Vec<String> = multi
                .iter()
                .filter(|(_, validated)| {
                    validated.branches.iter().any(|branch| {
                        branch.sequence == 0
                            && branch.info.parent.as_deref() == Some(ROOT_BRANCH_ID)
                    })
                })
                .map(|(id, _)| id.clone())
                .collect();
            if !zero_seq_ids.is_empty() {
                let fork_rows = self
                    .query_cancellable(
                        "SELECT session_id, MAX(sequence) \
                         FROM timeline_events \
                         WHERE session_id = ANY($1) AND branch_id = 'main' \
                         AND kind = 'session/forked' \
                         GROUP BY session_id",
                        &[&zero_seq_ids],
                        cancel.clone(),
                    )
                    .await?;
                for row in fork_rows {
                    let session_id: String = row.try_get(0).map_err(db_error)?;
                    let forked_at = number(&row, 1)?;
                    if let Some(entry) = facts.get_mut(&session_id) {
                        entry.forked_at = Some(forked_at);
                    }
                }
                let check_failed_ids: Vec<String> = multi
                    .iter()
                    .filter(|(id, validated)| {
                        facts.get(*id).is_some_and(|entry| {
                            !entry.default_corrupt
                                && needs_failed_children_check(validated, entry.forked_at)
                        })
                    })
                    .map(|(id, _)| id.clone())
                    .collect();
                if !check_failed_ids.is_empty() {
                    for id in &check_failed_ids {
                        if let Some(entry) = facts.get_mut(id) {
                            entry.failed_children = Some(HashSet::new());
                        }
                    }
                    let failed_rows = self
                        .query_cancellable(
                            "SELECT e.session_id, p.body \
                             FROM timeline_events e \
                             JOIN timeline_payloads p USING (session_id, branch_id, sequence) \
                             WHERE e.session_id = ANY($1) AND e.branch_id = 'main' \
                             AND e.kind = 'branch/create-failed'",
                            &[&check_failed_ids],
                            cancel,
                        )
                        .await?;
                    for row in failed_rows {
                        let session_id: String = row.try_get(0).map_err(db_error)?;
                        let body: &[u8] = row.try_get(1).map_err(db_error)?;
                        if let Some(entry) = facts.get_mut(&session_id) {
                            match serde_json::from_slice::<EventKind>(body) {
                                Ok(EventKind::BranchCreateFailed(
                                    dim_agent_types::BranchCreateFailedData::Failed {
                                        branch, ..
                                    }
                                    | dim_agent_types::BranchCreateFailedData::Cancelled {
                                        branch,
                                        ..
                                    },
                                )) => {
                                    if let Some(failed) = entry.failed_children.as_mut() {
                                        failed.insert(branch);
                                    }
                                }
                                _ => {
                                    entry.failed_children = None;
                                }
                            }
                        }
                    }
                }
            }

            for (session_id, validated) in &multi {
                let entry = facts.get(session_id).expect("multi session facts");
                if let Some(summary) = summarize_branches(validated, entry) {
                    resolved.insert(session_id.clone(), summary);
                } else {
                    tracing::warn!(session_id = %session_id, "Branch summary unavailable for catalog row");
                }
            }
        }

        for summary in sessions {
            summary.branches = resolved.remove(&summary.session.session_id);
        }
        Ok(())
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
            AND c.session_id<>ALL($3) AND s.origin<>'internal' AND s.archived_at_ms IS NULL AND ($4::text[] IS NULL OR c.cwd=ANY($4)) \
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

#[cfg(test)]
mod tests {
    use super::*;
    use deadpool_postgres::{Manager, Pool};
    use std::sync::{
        Arc, OnceLock,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio_postgres::config::SslMode;
    use tokio_postgres_rustls::MakeRustlsConnect;

    fn test_postgres_storage(port: u16) -> PostgresStorage {
        let mut config: tokio_postgres::Config =
            format!("postgres://dim@127.0.0.1:{port}/dim?sslmode=disable")
                .parse()
                .unwrap();
        config.ssl_mode(SslMode::Disable);
        let roots =
            rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let tls = MakeRustlsConnect::new(
            rustls::ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth(),
        );
        let pool = Pool::builder(Manager::new(config, tls.clone()))
            .build()
            .unwrap();
        PostgresStorage {
            pool,
            tls,
            store_id: "test-store".into(),
            initialized: OnceLock::new(),
            round_trip: Duration::from_millis(1),
            output_root: OnceLock::new(),
            launch_flights: Default::default(),
        }
    }

    #[tokio::test]
    async fn thread_reference_targets_cancel_exits_within_budget_when_backend_stalls() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let cancel_count = Arc::new(AtomicUsize::new(0));
        let (query_tx, mut query_rx) = tokio::sync::watch::channel(false);
        let (closed_tx, mut closed_rx) = tokio::sync::watch::channel(false);

        let cancels = cancel_count.clone();
        let server = tokio::spawn(async move {
            let mut primary_task = None;
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let mut header = [0u8; 8];
                if socket.read_exact(&mut header).await.is_err() {
                    continue;
                }
                let length = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
                let code = u32::from_be_bytes([header[4], header[5], header[6], header[7]]);
                if length == 16 && code == 80877102 {
                    let mut rest = [0u8; 8];
                    let _ = socket.read_exact(&mut rest).await;
                    cancels.fetch_add(1, Ordering::SeqCst);
                    drop(socket);
                    continue;
                }
                let remaining = (length as usize).saturating_sub(8);
                let mut body = vec![0u8; remaining];
                if socket.read_exact(&mut body).await.is_err() {
                    continue;
                }
                let mut ready = Vec::new();
                ready.extend_from_slice(&[b'R', 0, 0, 0, 8, 0, 0, 0, 0]);
                ready.extend_from_slice(&[b'K', 0, 0, 0, 12, 0, 0, 0, 42, 0, 0, 0, 99]);
                ready.extend_from_slice(&[b'Z', 0, 0, 0, 5, b'I']);
                if socket.write_all(&ready).await.is_err() {
                    continue;
                }
                let query_tx = query_tx.clone();
                let closed_tx = closed_tx.clone();
                primary_task = Some(tokio::spawn(async move {
                    let mut buf = [0u8; 256];
                    if socket.read(&mut buf).await.unwrap_or(0) > 0 {
                        let _ = query_tx.send(true);
                        loop {
                            match socket.read(&mut buf).await {
                                Ok(0) | Err(_) => {
                                    let _ = closed_tx.send(true);
                                    break;
                                }
                                Ok(_) => {}
                            }
                        }
                    }
                }));
            }
            if let Some(task) = primary_task {
                task.abort();
            }
        });

        let store = test_postgres_storage(port);

        let cancel = CancellationToken::new();
        let read_cancel = cancel.clone();
        let read = tokio::spawn(async move {
            store
                .thread_reference_targets(
                    &["target".to_owned()],
                    4,
                    &["default".to_owned()],
                    &HashSet::new(),
                    read_cancel,
                )
                .await
        });

        tokio::time::timeout(Duration::from_secs(2), query_rx.wait_for(|&seen| seen))
            .await
            .expect("query must reach backend")
            .unwrap();
        cancel.cancel();

        let outcome = tokio::time::timeout(Duration::from_secs(4), read)
            .await
            .expect("cancelled thread_reference_targets must exit within bounded budget")
            .unwrap();
        assert!(
            matches!(outcome, Err(AgentError::Cancelled(_))),
            "expected Cancelled error, got {outcome:?}"
        );
        assert!(
            cancel_count.load(Ordering::SeqCst) >= 1,
            "at least one PostgreSQL CancelRequest must be sent"
        );
        tokio::time::timeout(Duration::from_secs(2), closed_rx.wait_for(|&closed| closed))
            .await
            .expect("stalled backend socket must be closed when discarded")
            .unwrap();
        server.abort();
    }

    fn pg_frame(tag: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(5 + payload.len());
        out.push(tag);
        out.extend_from_slice(&((payload.len() + 4) as u32).to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    fn pg_row_desc(cols: &[(&str, u32)]) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(&(cols.len() as i16).to_be_bytes());
        for &(name, oid) in cols {
            buf.extend_from_slice(name.as_bytes());
            buf.push(0);
            buf.extend_from_slice(&0i32.to_be_bytes());
            buf.extend_from_slice(&0i16.to_be_bytes());
            buf.extend_from_slice(&oid.to_be_bytes());
            buf.extend_from_slice(&(-1i16).to_be_bytes());
            buf.extend_from_slice(&(-1i32).to_be_bytes());
            buf.extend_from_slice(&1i16.to_be_bytes());
        }
        pg_frame(b'T', &buf)
    }

    fn pg_data_row(values: &[Option<&[u8]>]) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(&(values.len() as i16).to_be_bytes());
        for value in values {
            match value {
                None => buf.extend_from_slice(&(-1i32).to_be_bytes()),
                Some(bytes) => {
                    buf.extend_from_slice(&(bytes.len() as i32).to_be_bytes());
                    buf.extend_from_slice(bytes);
                }
            }
        }
        pg_frame(b'D', &buf)
    }

    fn pg_param_desc(oids: &[u32]) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(&(oids.len() as i16).to_be_bytes());
        for &oid in oids {
            buf.extend_from_slice(&oid.to_be_bytes());
        }
        pg_frame(b't', &buf)
    }

    #[tokio::test]
    async fn thread_reference_targets_skips_events_for_single_branch_and_handles_fork() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let queries = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let active = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));

        let recorded = queries.clone();
        let active_ids = active.clone();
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

            let mut parsed: HashMap<String, String> = HashMap::new();
            let mut bound_sql = String::new();
            let mut in_tx = false;
            loop {
                let mut msg = [0u8; 5];
                if socket.read_exact(&mut msg).await.is_err() {
                    break;
                }
                let tag = msg[0];
                let body_len =
                    u32::from_be_bytes([msg[1], msg[2], msg[3], msg[4]]).saturating_sub(4) as usize;
                let mut body = vec![0u8; body_len];
                if socket.read_exact(&mut body).await.is_err() {
                    break;
                }
                let mut out = Vec::new();
                match tag {
                    b'Q' => {
                        let sql = std::str::from_utf8(&body)
                            .unwrap_or("")
                            .trim_end_matches('\0');
                        if sql.starts_with("BEGIN") {
                            in_tx = true;
                            out.extend_from_slice(&pg_frame(b'C', b"BEGIN\0"));
                        } else if sql.starts_with("COMMIT") {
                            in_tx = false;
                            out.extend_from_slice(&pg_frame(b'C', b"COMMIT\0"));
                        } else {
                            out.extend_from_slice(&pg_frame(b'C', b"OK\0"));
                        }
                        out.extend_from_slice(&[b'Z', 0, 0, 0, 5, if in_tx { b'T' } else { b'I' }]);
                    }
                    b'P' => {
                        let mut parts = body.split(|&b| b == 0);
                        let name =
                            String::from_utf8_lossy(parts.next().unwrap_or(&[])).into_owned();
                        let sql = String::from_utf8_lossy(parts.next().unwrap_or(&[])).into_owned();
                        recorded.lock().unwrap().push(sql.clone());
                        parsed.insert(name, sql);
                        out.extend_from_slice(&pg_frame(b'1', &[]));
                    }
                    b'D' => {
                        let name = String::from_utf8_lossy(
                            body.get(1..)
                                .unwrap_or(&[])
                                .split(|&b| b == 0)
                                .next()
                                .unwrap_or(&[]),
                        )
                        .into_owned();
                        let sql = parsed.get(&name).map(String::as_str).unwrap_or("");
                        if sql.contains("FROM session_catalog") {
                            out.extend_from_slice(&pg_param_desc(&[1009, 23, 1009]));
                            out.extend_from_slice(&pg_row_desc(&[
                                ("session_id", 25),
                                ("cwd", 25),
                                ("origin", 25),
                                ("revision", 20),
                                ("title", 17),
                                ("title_source", 25),
                                ("preview", 17),
                            ]));
                        } else if sql.contains("FROM timeline_branches") {
                            out.extend_from_slice(&pg_param_desc(&[1009]));
                            out.extend_from_slice(&pg_row_desc(&[
                                ("session_id", 25),
                                ("branch_id", 25),
                                ("sequence", 20),
                            ]));
                        } else if sql.contains("kind, default_branch") {
                            out.extend_from_slice(&pg_param_desc(&[1009]));
                            out.extend_from_slice(&pg_row_desc(&[
                                ("session_id", 25),
                                ("kind", 25),
                                ("default_branch", 25),
                            ]));
                        } else {
                            out.extend_from_slice(&pg_param_desc(&[1009]));
                            out.extend_from_slice(&pg_row_desc(&[
                                ("session_id", 25),
                                ("default_branch", 25),
                            ]));
                        }
                    }
                    b'B' => {
                        let mut parts = body.split(|&b| b == 0);
                        let _portal = parts.next();
                        let stmt =
                            String::from_utf8_lossy(parts.next().unwrap_or(&[])).into_owned();
                        bound_sql = parsed.get(&stmt).cloned().unwrap_or_default();
                        out.extend_from_slice(&pg_frame(b'2', &[]));
                    }
                    b'E' => {
                        let ids = active_ids.lock().unwrap().clone();
                        let zero_i64 = 0i64.to_be_bytes();
                        if bound_sql.contains("FROM session_catalog") {
                            for id in &ids {
                                out.extend_from_slice(&pg_data_row(&[
                                    Some(id.as_bytes()),
                                    Some(b"/work"),
                                    Some(b"client"),
                                    Some(&zero_i64),
                                    None,
                                    None,
                                    Some(b"hello"),
                                ]));
                            }
                        } else if bound_sql.contains("FROM timeline_branches") {
                            for id in &ids {
                                let pairs: &[(&str, i64)] = match id.as_str() {
                                    "pg-single" => &[("main", 7)],
                                    "pg-multi" => &[("main", 5), ("side-old", 12), ("side", 19)],
                                    "pg-forked" => &[("main", 6), ("side", 19)],
                                    "pg-unswitched" => &[("main", 4), ("side", 9)],
                                    _ => &[],
                                };
                                for &(branch, seq) in pairs {
                                    let seq_bytes = seq.to_be_bytes();
                                    out.extend_from_slice(&pg_data_row(&[
                                        Some(id.as_bytes()),
                                        Some(branch.as_bytes()),
                                        Some(&seq_bytes),
                                    ]));
                                }
                            }
                        } else if bound_sql.contains("FROM timeline_events") {
                            let stored_events: &[(&str, i64, &str, Option<&str>)] = &[
                                ("pg-multi", 2, "branch/default", Some("side-old")),
                                ("pg-multi", 4, "branch/default", Some("side")),
                                ("pg-forked", 1, "branch/default", Some("side")),
                                ("pg-forked", 2, "session/forked", Some("main")),
                            ];
                            if bound_sql.contains("kind, default_branch") {
                                for id in &ids {
                                    if let Some(&(_, _, kind, branch)) = stored_events
                                        .iter()
                                        .filter(|&&(sid, _, k, _)| {
                                            sid == id
                                                && (k == "branch/default" || k == "session/forked")
                                        })
                                        .max_by_key(|&&(_, seq, _, _)| seq)
                                    {
                                        out.extend_from_slice(&pg_data_row(&[
                                            Some(id.as_bytes()),
                                            Some(kind.as_bytes()),
                                            branch.map(str::as_bytes),
                                        ]));
                                    }
                                }
                            } else {
                                for id in &ids {
                                    let default_row = stored_events
                                        .iter()
                                        .filter(|&&(sid, _, k, _)| {
                                            sid == id && k == "branch/default"
                                        })
                                        .max_by_key(|&&(_, seq, _, _)| seq);
                                    let forked_seq = stored_events
                                        .iter()
                                        .filter(|&&(sid, _, k, _)| {
                                            sid == id && k == "session/forked"
                                        })
                                        .map(|&(_, seq, _, _)| seq)
                                        .max();
                                    if let Some(&(_, default_seq, _, branch)) = default_row
                                        && forked_seq.is_none_or(|forked| default_seq > forked)
                                    {
                                        out.extend_from_slice(&pg_data_row(&[
                                            Some(id.as_bytes()),
                                            branch.map(str::as_bytes),
                                        ]));
                                    }
                                }
                            }
                        }
                        out.extend_from_slice(&pg_frame(b'C', b"SELECT 1\0"));
                    }
                    b'C' => out.extend_from_slice(&pg_frame(b'3', &[])),
                    b'S' => {
                        out.extend_from_slice(&[b'Z', 0, 0, 0, 5, if in_tx { b'T' } else { b'I' }]);
                    }
                    b'X' => break,
                    _ => {}
                }
                if !out.is_empty() && socket.write_all(&out).await.is_err() {
                    break;
                }
            }
        });

        let store = test_postgres_storage(port);
        let run_case = |ids: &[&str], live: &[&str]| {
            let store = &store;
            let queries = queries.clone();
            let active = active.clone();
            let id_vec: Vec<String> = ids.iter().map(|s| (*s).to_owned()).collect();
            let live_set: HashSet<String> = live.iter().map(|s| (*s).to_owned()).collect();
            async move {
                queries.lock().unwrap().clear();
                *active.lock().unwrap() = id_vec.clone();
                let res = store
                    .thread_reference_targets(
                        &id_vec,
                        4,
                        &["default".to_owned()],
                        &live_set,
                        CancellationToken::new(),
                    )
                    .await
                    .unwrap();
                let ran = queries.lock().unwrap().clone();
                (res, ran)
            }
        };

        let (live_res, live_sql) = run_case(&["pg-multi"], &["pg-multi"]).await;
        assert!(live_res.contains_key("pg-multi"));
        assert!(
            !live_sql.iter().any(|s| s.contains("timeline_branches")
                || s.contains("timeline_events")
                || s.contains("timeline_payloads")),
            "live PG target must not read timeline tables: {live_sql:?}"
        );

        let (single_res, single_sql) = run_case(&["pg-single"], &[]).await;
        assert_eq!(single_res["pg-single"].default_branch_id, "main");
        assert_eq!(single_res["pg-single"].as_of, 7);
        assert!(
            !single_sql
                .iter()
                .any(|s| s.contains("timeline_events") || s.contains("timeline_payloads")),
            "unloaded single-branch PG target must read zero timeline_events or timeline_payloads: {single_sql:?}"
        );

        let (multi_res, multi_sql) =
            run_case(&["pg-multi", "pg-forked", "pg-unswitched"], &[]).await;
        assert_eq!(multi_res["pg-multi"].default_branch_id, "side");
        assert_eq!(multi_res["pg-multi"].as_of, 19);
        assert_eq!(multi_res["pg-forked"].default_branch_id, "main");
        assert_eq!(multi_res["pg-forked"].as_of, 6);
        assert_eq!(multi_res["pg-unswitched"].default_branch_id, "main");
        assert_eq!(multi_res["pg-unswitched"].as_of, 4);
        assert!(
            !multi_sql.iter().any(|s| s.contains("timeline_payloads")
                || s.contains("timeline_inputs")
                || s.contains("timeline_outputs")
                || s.contains("timeline_tool_results")
                || s.contains("timeline_facts")),
            "unloaded multi-branch PG target must never read timeline_payloads: {multi_sql:?}"
        );
        assert!(
            multi_sql.iter().any(|s| s == THREAD_TARGET_DEFAULT_SQL
                && s.contains("MATERIALIZED")
                && s.contains("unnest($1::text[])")
                && s.contains("LIMIT 1")
                && s.contains("branch/default")
                && s.contains("session/forked")
                && !s.contains("DISTINCT ON")),
            "PG multi-branch lookup must use MATERIALIZED dual LIMIT 1 probes: {multi_sql:?}"
        );

        server.abort();
    }
}
