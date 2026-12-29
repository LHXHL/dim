use super::{
    SessionStore, metadata,
    postgres::catalog::Visibility,
    sqlite::error,
    timeline::{Row, SessionBackend, read_sequence, stored_origin, validate_directory},
};
use crate::protocol::{
    BranchSummary, Catalog, CatalogResult, SessionInfo, SessionOrigin, SessionSummary,
    WorkspaceSummaries, WorkspaceSummariesResult, WorkspaceSummary,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use dim_agent_capabilities::host::{CancelledFn, call_until_cancelled};
use dim_agent_runtime::{AgentError, BranchRecord, Result, StoredBranch};
use dim_agent_types::{
    ContentBlock, EventKind, InputMessageData, ModelId, ROOT_BRANCH_ID, markup::runtime_context,
};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use tokio_util::sync::CancellationToken;

const DECODABLE: &str = "json_valid(s.config) \
     AND json_type(s.config, '$.model.providerId') = 'text' \
     AND json_type(s.config, '$.model.modelId') = 'text'";

fn ordering_digest(workspaces: &[WorkspaceSummary]) -> String {
    let mut hasher = Sha256::new();
    for workspace in workspaces {
        hasher.update(workspace.latest_updated_at.to_le_bytes());
        hasher.update(workspace.cwd.as_bytes());
        hasher.update([0]);
    }
    format!("{:x}", hasher.finalize())
}

pub(super) fn create(connection: &Connection, session: &str) -> Result<()> {
    connection.execute(
        "INSERT INTO session_catalog SELECT session_id, created_at_ms, NULL, json_extract(config, '$.cwd') FROM agent_sessions WHERE session_id=?1",
        [session],
    ).map_err(error)?;
    Ok(())
}

pub fn initialize_session_catalog(connection: &Connection, session: &str) -> Result<()> {
    create(connection, session)?;
    refresh(connection, session, ROOT_BRANCH_ID)
}

pub(super) fn input_preview(input: &InputMessageData) -> Option<String> {
    let user = input.user.as_ref()?;
    let text = user
        .content
        .iter()
        .enumerate()
        .filter_map(|(index, block)| match block {
            ContentBlock::Text { text } if !runtime_context(index, text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    (!text.is_empty()).then(|| truncate_preview(&text, 120))
}

pub(crate) fn truncate_preview(value: &str, limit: usize) -> String {
    let mut chars = value.chars();
    let mut result: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        result.pop();
        result.push('…');
    }
    result
}

pub(crate) const ACTIVITY_KINDS: &[&str] = &[
    "input/message",
    "turn/end",
    "branch/create",
    "session/forked",
];

pub(crate) fn activity(kind: &EventKind) -> bool {
    match kind {
        EventKind::InputMessage(input) => input.user.is_some(),
        other => ACTIVITY_KINDS.contains(&other.key()),
    }
}

fn activity_selection() -> String {
    let kinds = ACTIVITY_KINDS
        .iter()
        .map(|kind| format!("'{kind}'"))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "(kind IN ({kinds}) AND NOT (kind = 'input/message' AND json_extract(body, '$.record.event.data.user') IS NULL))"
    )
}

pub(super) fn refresh(connection: &Connection, session: &str, default: &str) -> Result<()> {
    refresh_activity(connection, session, default)?;
    refresh_preview(connection, session)
}

pub(super) fn refresh_activity(
    connection: &Connection,
    session: &str,
    default: &str,
) -> Result<()> {
    let last: Option<String> = connection
        .query_row(
            &format!(
                "SELECT body FROM timeline_events WHERE session_id=?1 AND branch_id=?2 AND {} ORDER BY sequence DESC LIMIT 1",
                activity_selection()
            ),
            params![session, default],
            |row| row.get(0),
        )
        .optional()
        .map_err(error)?;
    let latest = last
        .map(|body| stored_timestamp(&body, false))
        .transpose()?;
    let opening = if latest.is_none() && default != ROOT_BRANCH_ID {
        let first: Option<String> = connection
            .query_row(
                "SELECT body FROM timeline_events WHERE session_id=?1 AND branch_id=?2 ORDER BY sequence ASC LIMIT 1",
                params![session, default],
                |row| row.get(0),
            )
            .optional()
            .map_err(error)?;
        first
            .map(|body| stored_timestamp(&body, true))
            .transpose()?
    } else {
        None
    };
    let updated_at = activity_time(latest, opening, default, || created_at(connection, session))?;
    connection
        .execute(
            "UPDATE session_catalog SET updated_at_ms=?2 WHERE session_id=?1",
            params![session, i64::try_from(updated_at).map_err(error)?],
        )
        .map_err(error)?;
    Ok(())
}

pub(crate) fn activity_time(
    latest: Option<u64>,
    opening: Option<u64>,
    default: &str,
    created_at: impl FnOnce() -> Result<u64>,
) -> Result<u64> {
    match (latest, opening, default != ROOT_BRANCH_ID) {
        (Some(at), _, _) => Ok(at),
        (None, Some(at), true) => Ok(at),
        (None, _, _) => created_at(),
    }
}

fn stored_timestamp(body: &str, opening: bool) -> Result<u64> {
    let row: Row = serde_json::from_str(body).map_err(error)?;
    let wire = if opening {
        row.wires().first()
    } else {
        row.wires().last()
    };
    wire.and_then(|wire| wire.event["create_at"].as_u64())
        .ok_or_else(|| error("catalog activity event has no timestamp"))
}

fn created_at(connection: &Connection, session: &str) -> Result<u64> {
    Ok(connection
        .query_row(
            "SELECT created_at_ms FROM agent_sessions WHERE session_id=?1",
            [session],
            |row| row.get::<_, i64>(0),
        )
        .optional()
        .map_err(error)?
        .ok_or_else(|| error("catalog Session has no creation time"))? as u64)
}

pub(super) fn refresh_preview(connection: &Connection, session: &str) -> Result<()> {
    let preview: Option<String> = connection
        .query_row(
            "SELECT preview FROM session_catalog WHERE session_id=?1",
            [session],
            |row| row.get(0),
        )
        .map_err(error)?;
    if preview.is_some() {
        return Ok(());
    }
    let boundary: Option<String> = connection.query_row(
        "SELECT body FROM timeline_events WHERE session_id=?1 AND branch_id='main' AND sequence<=256 ORDER BY sequence DESC LIMIT 1",
        [session], |row| row.get(0),
    ).optional().map_err(error)?;
    let Some(body) = boundary else { return Ok(()) };
    let row: Row = serde_json::from_str(&body).map_err(error)?;
    let end = row
        .wires()
        .iter()
        .rev()
        .find(|wire| wire.event["sequence"].as_u64().is_some_and(|s| s <= 256))
        .ok_or_else(|| error("catalog preview boundary is missing"))?
        .batch_end;
    let mut query = connection.prepare_cached(
        "SELECT body FROM timeline_events WHERE session_id=?1 AND branch_id='main' AND sequence<=?2 AND kind='input/message' ORDER BY sequence",
    ).map_err(error)?;
    let rows = query
        .query_map(
            params![session, i64::try_from(end).map_err(error)?],
            |row| row.get::<_, String>(0),
        )
        .map_err(error)?;
    for body in rows {
        let row: Row = serde_json::from_str(&body.map_err(error)?).map_err(error)?;
        let Row::Event { record } = row else {
            return Err(error("catalog input is not an event row"));
        };
        let input: InputMessageData =
            serde_json::from_value(record.event["data"].clone()).map_err(error)?;
        if input.user.is_some() {
            let preview = input_preview(&input);
            connection
                .execute(
                    "UPDATE session_catalog SET preview=?2 WHERE session_id=?1",
                    params![session, preview],
                )
                .map_err(error)?;
            break;
        }
    }
    Ok(())
}

pub(super) fn backfill(connection: &Connection) -> Result<()> {
    let sessions = connection
        .prepare("SELECT session_id FROM agent_sessions")
        .map_err(error)?
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(error)?;
    for session in sessions {
        let present: bool = connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM session_catalog WHERE session_id=?1)",
                [&session],
                |row| row.get::<_, i64>(0),
            )
            .map_err(error)?
            != 0;
        if !present {
            create(connection, &session)?;
        }
        refresh(connection, &session, ROOT_BRANCH_ID)?;
    }
    Ok(())
}

#[cfg(any(test, feature = "testing"))]
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ThreadLookupReadTrace {
    pub reads: Vec<(String, String)>,
    pub body_lookups: Vec<(String, String, i64)>,
}

const SQLITE_THREAD_DEFAULT_PROBE_SQL: &str = "SELECT \
    (SELECT sequence FROM timeline_events INDEXED BY timeline_events_by_kind \
     WHERE session_id = ?1 AND branch_id = 'main' AND kind = 'branch/default' \
     ORDER BY sequence DESC LIMIT 1), \
    (SELECT sequence FROM timeline_events INDEXED BY timeline_events_by_kind \
     WHERE session_id = ?1 AND branch_id = 'main' AND kind = 'session/forked' \
     ORDER BY sequence DESC LIMIT 1)";

const SQLITE_THREAD_DEFAULT_BODY_SQL: &str = "SELECT CASE WHEN json_valid(body) \
                  AND json_type(body, '$.record.event.data.branch') = 'text' \
             THEN json_extract(body, '$.record.event.data.branch') END \
 FROM timeline_events \
 WHERE session_id = ?1 AND branch_id = 'main' AND sequence = ?2";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadReferenceTarget {
    pub session_id: String,
    pub cwd: String,
    pub origin: SessionOrigin,
    pub title: Option<String>,
    pub preview: Option<String>,
    pub default_branch_id: String,
    pub as_of: u64,
}

pub(crate) async fn thread_reference_targets(
    store: &SessionStore,
    session_ids: Vec<String>,
    version: u32,
    hosts: Vec<String>,
    live_ids: HashSet<String>,
    cancel: CancellationToken,
    #[cfg(feature = "testing")] trace: Option<
        std::sync::Arc<std::sync::Mutex<ThreadLookupReadTrace>>,
    >,
) -> Result<HashMap<String, ThreadReferenceTarget>> {
    if session_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let timeline = match &store.backend {
        SessionBackend::Sqlite(timeline) => timeline,
        SessionBackend::Postgres(timeline) => {
            return timeline
                .db
                .thread_reference_targets(&session_ids, version, &hosts, &live_ids, cancel)
                .await;
        }
    };
    timeline
        .db
        .run_read_cancellable(cancel, move |connection| {
            read_thread_reference_targets_sqlite(
                connection,
                &session_ids,
                version,
                &hosts,
                &live_ids,
                #[cfg(feature = "testing")]
                trace.as_ref(),
                #[cfg(all(test, not(feature = "testing")))]
                None,
            )
        })
        .await
}

impl SessionStore {
    pub async fn catalog_updated_at(&self, session: &str) -> Result<Option<u64>> {
        let timeline = match &self.backend {
            SessionBackend::Sqlite(timeline) => timeline,
            SessionBackend::Postgres(timeline) => {
                return timeline.db.catalog_updated_at(session).await;
            }
        };
        let session = session.to_owned();
        timeline
            .db
            .run_read(move |connection| {
                connection
                    .query_row(
                        "SELECT updated_at_ms FROM session_catalog WHERE session_id=?1",
                        [session],
                        |row| row.get::<_, i64>(0),
                    )
                    .optional()
                    .map_err(error)
                    .map(|value| value.map(|value| value as u64))
            })
            .await
    }

    pub async fn catalog(
        &self,
        request: Catalog,
        agent: Option<String>,
        version: u32,
        hosts: Vec<String>,
        closed: Vec<String>,
        cancelled: CancelledFn,
    ) -> Result<CatalogResult> {
        let token = CancellationToken::new();
        let _cancel_on_drop = token.clone().drop_guard();
        let cancel = token.clone();
        call_until_cancelled(cancelled, token, async move {
            let archived = request.archived.unwrap_or_default();
            let digest = format!(
                "{:x}",
                Sha256::digest(
                    serde_json::to_vec(&(
                        &request.query,
                        &request.cwd,
                        &request.session_ids,
                        request.with_preview,
                        request.with_internal,
                        request.with_acp_sessions,
                        request.with_acp_history,
                        request.with_automation_sessions,
                        request.include_closed,
                        archived,
                    ))
                    .map_err(error)?
                )
            );
            let cursor = request
                .cursor
                .as_ref()
                .map(|cursor| {
                    let invalid = || AgentError::InvalidInput("invalid catalog cursor".into());
                    let bytes = URL_SAFE_NO_PAD.decode(cursor).map_err(|_| invalid())?;
                    let (time, id, filters): (u64, String, String) =
                        serde_json::from_slice(&bytes).map_err(|_| invalid())?;
                    if filters != digest || time > i64::MAX as u64 {
                        return Err(invalid());
                    }
                    Ok((time, id))
                })
                .transpose()?;
            let limit = request.limit;
            let timeline = match &self.backend {
                SessionBackend::Sqlite(timeline) => timeline,
                SessionBackend::Postgres(timeline) => {
                    let visibility = Visibility {
                        version,
                        hosts: &hosts,
                        closed: &closed,
                    };
                    let page = timeline
                        .db
                        .catalog(request, agent, visibility, cursor, cancel.clone())
                        .await?;
                    let mut result = page.finish(limit, &digest)?;
                    if !result.sessions.is_empty() {
                        timeline
                            .db
                            .attach_branch_summaries(&mut result.sessions, cancel)
                            .await?;
                    }
                    return Ok(result);
                }
            };
            timeline.db.run_read_cancellable(cancel, move |connection| {
            let acp_history = request.with_acp_sessions && request.with_acp_history;
            let preview_order = request.with_preview && !acp_history;
            let forced_index = match (request.session_ids.is_some(), preview_order) {
                (true, _) => "".to_owned(),
                (false, true) => " INDEXED BY session_catalog_with_preview".to_owned(),
                (false, false) => " INDEXED BY session_catalog_by_activity".to_owned(),
            };
            let mut sql = format!(
                "SELECT c.session_id AS session_id, c.cwd, s.created_at_ms, b.sequence, o.agent_id, \
                 m.revision, m.title, m.title_source, c.preview, c.updated_at_ms AS updated_at_ms, \
                 CASE WHEN json_valid(s.config) THEN json_extract(s.config, '$.model.providerId') END, \
                 CASE WHEN json_valid(s.config) THEN json_extract(s.config, '$.model.modelId') END, \
                 s.origin, s.leader_session_id, s.archived_at_ms \
                 FROM session_catalog c{forced_index} CROSS JOIN agent_sessions s ON s.session_id=c.session_id \
                 CROSS JOIN session_owners o ON o.session_id=c.session_id \
                 CROSS JOIN timeline_branches b ON b.session_id=c.session_id AND b.branch_id='main' \
                 LEFT JOIN session_metadata m ON m.session_id=c.session_id \
                 WHERE o.protocol_version<=?1 \
                 AND (c.session_id NOT IN (SELECT value FROM json_each(?2)){}) \
                 AND ({DECODABLE})",
                if acp_history { " OR s.origin = 'acp'" } else { "" }
            );
            let closed = serde_json::to_string(&closed).map_err(error)?.into();
            let mut values: Vec<rusqlite::types::Value> =
                vec![i64::from(version).into(), closed];
            if !hosts.is_empty() {
                values.push(serde_json::to_string(&hosts).map_err(error)?.into());
                sql.push_str(&format!(
                    " AND o.agent_id IN (SELECT value FROM json_each(?{}))",
                    values.len()
                ));
            }
            if request.with_preview {
                sql.push_str(if acp_history { " AND (c.preview IS NOT NULL OR s.origin = 'acp')" } else { " AND c.preview IS NOT NULL" });
            }
            if !request.with_internal { sql.push_str(" AND s.origin != 'internal'"); }
            if !request.with_acp_sessions { sql.push_str(" AND s.origin != 'acp'"); }
            if !request.with_automation_sessions { sql.push_str(" AND s.origin != 'automation'"); }
            match archived {
                crate::protocol::ArchivedFilter::Exclude => {
                    sql.push_str(" AND s.archived_at_ms IS NULL");
                }
                crate::protocol::ArchivedFilter::Include => {}
                crate::protocol::ArchivedFilter::Only => {
                    sql.push_str(" AND s.archived_at_ms IS NOT NULL");
                }
            }
            if let Some(agent) = agent { values.push(agent.into()); sql.push_str(&format!(" AND o.agent_id=?{}", values.len())); }
            if let Some(cwd) = request.cwd { values.push(serde_json::to_string(&cwd).map_err(error)?.into()); sql.push_str(&format!(" AND c.cwd IN (SELECT value FROM json_each(?{}))", values.len())); }
            if let Some(session_ids) = request.session_ids { values.push(serde_json::to_string(&session_ids).map_err(error)?.into()); sql.push_str(&format!(" AND c.session_id IN (SELECT value FROM json_each(?{}))", values.len())); }
            if let Some(query) = request.query {
                values.push(query.to_lowercase().into()); let p = values.len();
                sql.push_str(&format!(" AND (instr(catalog_fold(c.session_id),?{p})>0 OR instr(catalog_fold(c.cwd),?{p})>0 OR instr(catalog_fold(c.preview),?{p})>0 OR instr(catalog_fold(m.title),?{p})>0 OR instr(catalog_fold(CASE WHEN json_valid(s.config) THEN json_extract(s.config,'$.model.providerId') END),?{p})>0 OR instr(catalog_fold(CASE WHEN json_valid(s.config) THEN json_extract(s.config,'$.model.modelId') END),?{p})>0)"));
            }
            if let Some((time, id)) = cursor {
                values.push((time as i64).into());
                let time = values.len();
                values.push(id.into());
                let id = values.len();
                sql = format!("{sql} AND c.updated_at_ms=?{time} AND c.session_id>?{id} UNION ALL {sql} AND c.updated_at_ms<?{time}");
            }
            sql.push_str(" ORDER BY updated_at_ms DESC, session_id");
            if let Some(limit) = request.limit { values.push(((limit+1) as i64).into()); sql.push_str(&format!(" LIMIT ?{}", values.len())); }
            let mut statement = connection.prepare_cached(&sql).map_err(error)?;
            let mut rows = statement.query(rusqlite::params_from_iter(values)).map_err(error)?;
            let mut sessions = Vec::new();
            let mut fetched = 0usize;
            let mut last: Option<(u64, String)> = None;
            while let Some(row) = rows.next().map_err(error)? {
                fetched += 1;
                let id: String = match row.get(0) {
                    Ok(id) => id,
                    Err(error) => {
                        tracing::error!(%error, "Invalid Session catalog row");
                        continue;
                    }
                };
                if let Ok(updated_at) = read_sequence(row, 9) {
                    last = Some((updated_at, id.clone()));
                }
                let parsed = (|| -> Result<SessionSummary> {
                    Ok(SessionSummary {
                        attention: None,
                        session: SessionInfo {
                            session_id: id.clone(),
                            cwd: row.get(1).map_err(error)?,
                            created_at: read_sequence(row, 2).map_err(error)?,
                            sequence: read_sequence(row, 3).map_err(error)?,
                            agent_id: Some(row.get(4).map_err(error)?),
                            title: Some(metadata::decode(row, 5).map_err(error)?.into()),
                            model: ModelId {
                                provider_id: row.get(10).map_err(error)?,
                                model_id: row.get(11).map_err(error)?,
                            },
                            origin: Some(stored_origin(row, 12)?),
                            parent_session_id: row.get(13).map_err(error)?,
                            archived_at: match row.get::<_, Option<i64>>(14).map_err(error)? {
                                Some(value) if value >= 0 => Some(value as u64),
                                Some(_) => {
                                    return Err(AgentError::Storage(
                                        "negative archived timestamp".into(),
                                    ));
                                }
                                None => None,
                            },
                            running: false,
                            attached_clients: 0,
                        },
                        preview: row.get(8).map_err(error)?,
                        updated_at: read_sequence(row, 9).map_err(error)?,
                        closed: false,
                        source_cwd: None,
                        branches: None,
                    })
                })();
                match parsed {
                    Ok(summary) => sessions.push(summary),
                    Err(error) => {
                        tracing::error!(session_id=%id, %error, "Invalid Session catalog row");
                    }
                }
            }
            let mut result = CatalogWindow { sessions, fetched, last }.finish(limit, &digest)?;
            if !result.sessions.is_empty() {
                attach_sqlite_branch_summaries(connection, &mut result.sessions)?;
            }
            Ok(result)
        }).await
        })
        .await
    }

    pub async fn workspace_summaries(
        &self,
        request: WorkspaceSummaries,
        version: u32,
        hosts: Vec<String>,
        closed: Vec<String>,
        cancel: CancellationToken,
    ) -> Result<WorkspaceSummariesResult> {
        let digest = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&(&request.cwds,)).map_err(error)?)
        );
        let cursor = request
            .cursor
            .as_ref()
            .map(|cursor| {
                let invalid = || AgentError::InvalidInput("invalid workspace cursor".into());
                let bytes = URL_SAFE_NO_PAD.decode(cursor).map_err(|_| invalid())?;
                let (time, cwd, filters, ordering): (u64, String, String, String) =
                    serde_json::from_slice(&bytes).map_err(|_| invalid())?;
                if filters != digest || time > i64::MAX as u64 {
                    return Err(invalid());
                }
                Ok((time, cwd, ordering))
            })
            .transpose()?;
        let limit = request.limit.unwrap_or(50);
        let mut workspaces = match &self.backend {
            SessionBackend::Postgres(timeline) => {
                let visibility = Visibility { version, hosts: &hosts, closed: &closed };
                timeline.db.workspace_summaries(request.cwds, visibility, cancel).await?
            },
            SessionBackend::Sqlite(timeline) => {
                timeline.db.run_read_cancellable(cancel, move |connection| {
            let mut sql = String::from(
                "SELECT cwd, session_count, non_acp_session_count, created_at, latest_updated_at FROM (\
                 SELECT c.cwd AS cwd, COUNT(*) AS session_count, \
                 SUM(CASE WHEN s.origin!='acp' THEN 1 ELSE 0 END) AS non_acp_session_count, \
                 MIN(s.created_at_ms) AS created_at, MAX(c.updated_at_ms) AS latest_updated_at \
                 FROM session_catalog c INDEXED BY session_catalog_by_workspace \
                 CROSS JOIN agent_sessions s ON s.session_id=c.session_id \
                 CROSS JOIN session_owners o ON o.session_id=c.session_id \
                 WHERE o.protocol_version<=?1 \
                 AND o.agent_id IN (SELECT value FROM json_each(?2)) \
                 AND s.origin!='internal' \
                 AND s.archived_at_ms IS NULL \
                 AND c.session_id NOT IN (SELECT value FROM json_each(?3))");
            sql.push_str(" AND (");
            sql.push_str(DECODABLE);
            sql.push(')');
            let hosts = serde_json::to_string(&hosts).map_err(error)?.into();
            let closed = serde_json::to_string(&closed).map_err(error)?.into();
            let mut values: Vec<rusqlite::types::Value> =
                vec![i64::from(version).into(), hosts, closed];
            if let Some(cwds) = request.cwds {
                values.push(serde_json::to_string(&cwds).map_err(error)?.into());
                sql.push_str(&format!(
                    " AND c.cwd IN (SELECT value FROM json_each(?{}))",
                    values.len()
                ));
            }
            sql.push_str(" GROUP BY c.cwd) ORDER BY latest_updated_at DESC, cwd");
            let mut statement = connection.prepare_cached(&sql).map_err(error)?;
            let mut rows = statement.query(rusqlite::params_from_iter(values)).map_err(error)?;
            let mut workspaces = Vec::new();
            while let Some(row) = rows.next().map_err(error)? {
                workspaces.push(WorkspaceSummary {
                    cwd: row.get(0).map_err(error)?,
                    session_count: read_sequence(row, 1).map_err(error)?,
                    non_acp_session_count: read_sequence(row, 2).map_err(error)?,
                    created_at: read_sequence(row, 3).map_err(error)?,
                    latest_updated_at: read_sequence(row, 4).map_err(error)?,
                });
            }
            Ok(workspaces)
        }).await?
            }
        };
        let ordering = ordering_digest(&workspaces);
        if let Some((_, _, stored)) = &cursor
            && *stored != ordering
        {
            return Err(AgentError::InvalidInput(
                "workspace cursor is stale; restart from the first page".into(),
            ));
        }
        let start = match &cursor {
            Some((time, cwd, _)) => workspaces
                .iter()
                .position(|workspace| {
                    workspace.latest_updated_at < *time
                        || (workspace.latest_updated_at == *time && workspace.cwd > *cwd)
                })
                .unwrap_or(workspaces.len()),
            None => 0,
        };
        let end = (start + limit).min(workspaces.len());
        let next_cursor = if workspaces.len() > end {
            let last = &workspaces[end - 1];
            Some(
                URL_SAFE_NO_PAD.encode(
                    serde_json::to_vec(&(last.latest_updated_at, &last.cwd, &digest, ordering))
                        .map_err(error)?,
                ),
            )
        } else {
            None
        };
        workspaces.truncate(end);
        workspaces.drain(..start);
        Ok(WorkspaceSummariesResult {
            workspaces,
            next_cursor,
        })
    }
}

fn read_thread_reference_targets_sqlite(
    connection: &mut Connection,
    session_ids: &[String],
    version: u32,
    hosts: &[String],
    live_ids: &HashSet<String>,
    #[cfg(any(test, feature = "testing"))] trace: Option<
        &std::sync::Arc<std::sync::Mutex<ThreadLookupReadTrace>>,
    >,
) -> Result<HashMap<String, ThreadReferenceTarget>> {
    #[cfg(any(test, feature = "testing"))]
    if let Some(trace) = trace {
        let log = trace.clone();
        let _ = connection.authorizer(Some(move |ctx: rusqlite::hooks::AuthContext<'_>| {
            if let rusqlite::hooks::AuthAction::Read {
                table_name,
                column_name,
            } = ctx.action
            {
                log.lock()
                    .unwrap()
                    .reads
                    .push((table_name.to_owned(), column_name.to_owned()));
            }
            rusqlite::hooks::Authorization::Allow
        }));
    }
    let outcome = (|| -> Result<HashMap<String, ThreadReferenceTarget>> {
        let tx = connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)
            .map_err(error)?;
        let encoded_ids = serde_json::to_string(session_ids).map_err(error)?;
        let encoded_hosts = serde_json::to_string(hosts).map_err(error)?;
        let sql = format!(
            "SELECT c.session_id, c.cwd, s.origin, m.revision, m.title, m.title_source, c.preview \
             FROM session_catalog c \
             CROSS JOIN agent_sessions s ON s.session_id = c.session_id \
             CROSS JOIN session_owners o ON o.session_id = c.session_id \
             LEFT JOIN session_metadata m ON m.session_id = c.session_id \
             WHERE c.session_id IN (SELECT value FROM json_each(?1)) \
               AND o.protocol_version <= ?2 \
               AND o.agent_id IN (SELECT value FROM json_each(?3)) \
               AND ({DECODABLE})"
        );
        let mut targets = HashMap::with_capacity(session_ids.len());
        {
            let mut statement = tx.prepare_cached(&sql).map_err(error)?;
            let mut rows = statement
                .query(params![&encoded_ids, i64::from(version), &encoded_hosts])
                .map_err(error)?;
            while let Some(row) = rows.next().map_err(error)? {
                let id: String = match row.get(0) {
                    Ok(id) => id,
                    Err(reason) => {
                        tracing::error!(%reason, "Invalid thread reference target row");
                        continue;
                    }
                };
                let parsed = (|| -> Result<ThreadReferenceTarget> {
                    let title = metadata::decode(row, 3)
                        .map_err(error)?
                        .title
                        .map(|title| title.text);
                    Ok(ThreadReferenceTarget {
                        session_id: id.clone(),
                        cwd: row.get(1).map_err(error)?,
                        origin: stored_origin(row, 2)?,
                        title,
                        preview: row.get(6).map_err(error)?,
                        default_branch_id: ROOT_BRANCH_ID.to_owned(),
                        as_of: 0,
                    })
                })();
                match parsed {
                    Ok(target) => {
                        targets.insert(id, target);
                    }
                    Err(reason) => {
                        tracing::error!(session_id = %id, %reason, "Invalid thread reference metadata row");
                    }
                }
            }
        }

        let unloaded_ids: Vec<String> = targets
            .keys()
            .filter(|id| !live_ids.contains(*id))
            .cloned()
            .collect();
        if !unloaded_ids.is_empty() {
            let encoded_unloaded = serde_json::to_string(&unloaded_ids).map_err(error)?;
            let mut branches_by_session: HashMap<String, HashMap<String, u64>> =
                HashMap::with_capacity(unloaded_ids.len());
            {
                let mut stmt = tx
                    .prepare_cached(
                        "SELECT session_id, branch_id, sequence \
                         FROM timeline_branches \
                         WHERE session_id IN (SELECT value FROM json_each(?1))",
                    )
                    .map_err(error)?;
                let mut rows = stmt.query([&encoded_unloaded]).map_err(error)?;
                while let Some(row) = rows.next().map_err(error)? {
                    let session_id: String = row.get(0).map_err(error)?;
                    let branch_id: String = row.get(1).map_err(error)?;
                    let sequence = read_sequence(row, 2).map_err(error)?;
                    branches_by_session
                        .entry(session_id)
                        .or_default()
                        .insert(branch_id, sequence);
                }
            }

            let mut multi_ids: Vec<(String, HashMap<String, u64>, u64)> = Vec::new();
            for id in unloaded_ids {
                let Some(branches) = branches_by_session.remove(&id) else {
                    targets.remove(&id);
                    continue;
                };
                let Some(&main_sequence) = branches.get(ROOT_BRANCH_ID) else {
                    targets.remove(&id);
                    continue;
                };
                if branches.len() == 1 {
                    if let Some(target) = targets.get_mut(&id) {
                        target.default_branch_id = ROOT_BRANCH_ID.to_owned();
                        target.as_of = main_sequence;
                    }
                } else {
                    multi_ids.push((id, branches, main_sequence));
                }
            }

            if !multi_ids.is_empty() {
                let mut default_probe = tx
                    .prepare_cached(SQLITE_THREAD_DEFAULT_PROBE_SQL)
                    .map_err(error)?;
                for (id, branches, main_sequence) in multi_ids {
                    let (default_seq, forked_seq): (Option<i64>, Option<i64>) = default_probe
                        .query_row([&id], |row| Ok((row.get(0)?, row.get(1)?)))
                        .map_err(error)?;
                    let (default_branch_id, as_of) = match default_seq {
                        Some(seq) if forked_seq.is_none_or(|forked| seq > forked) => {
                            #[cfg(any(test, feature = "testing"))]
                            if let Some(trace) = trace {
                                trace.lock().unwrap().body_lookups.push((
                                    id.clone(),
                                    ROOT_BRANCH_ID.to_owned(),
                                    seq,
                                ));
                            }
                            let mut default_body = tx
                                .prepare_cached(SQLITE_THREAD_DEFAULT_BODY_SQL)
                                .map_err(error)?;
                            let branch: Option<String> = default_body
                                .query_row(params![&id, seq], |row| row.get(0))
                                .optional()
                                .map_err(error)?
                                .flatten();
                            match branch.and_then(|name| {
                                branches
                                    .get(&name)
                                    .copied()
                                    .filter(|&head| name == ROOT_BRANCH_ID || head > 0)
                                    .map(|head| (name, head))
                            }) {
                                Some(pair) => pair,
                                None => (ROOT_BRANCH_ID.to_owned(), main_sequence),
                            }
                        }
                        _ => (ROOT_BRANCH_ID.to_owned(), main_sequence),
                    };
                    if let Some(target) = targets.get_mut(&id) {
                        target.default_branch_id = default_branch_id;
                        target.as_of = as_of;
                    }
                }
            }
        }

        Ok(targets)
    })();
    #[cfg(any(test, feature = "testing"))]
    if trace.is_some() {
        let _ = connection.authorizer(
            None::<fn(rusqlite::hooks::AuthContext<'_>) -> rusqlite::hooks::Authorization>,
        );
    }
    outcome
}

pub(super) struct ValidatedBranches {
    pub branches: Vec<StoredBranch>,
    pub ended: HashSet<String>,
}

#[derive(Default)]
pub(super) struct RootBranchFacts {
    pub default_branch: Option<String>,
    pub default_corrupt: bool,
    pub forked_at: Option<u64>,
    pub failed_children: Option<HashSet<String>>,
}

pub(super) fn partition_branch_directories<'a>(
    session_ids: impl IntoIterator<Item = &'a str>,
    mut grouped: HashMap<String, (BTreeMap<String, StoredBranch>, HashSet<String>)>,
    corrupt: &HashSet<String>,
) -> (
    HashMap<String, BranchSummary>,
    HashMap<String, ValidatedBranches>,
) {
    let mut resolved = HashMap::new();
    let mut multi = HashMap::new();
    for session_id in session_ids {
        if corrupt.contains(session_id) {
            continue;
        }
        let Some((branches, ended)) = grouped.remove(session_id) else {
            continue;
        };
        match validate_directory(branches) {
            Ok(ordered) if ordered.len() == 1 => {
                resolved.insert(
                    session_id.to_owned(),
                    BranchSummary {
                        default_branch_id: ROOT_BRANCH_ID.to_owned(),
                        branch_count: 1,
                        open_branch_count: 1,
                        has_branches: false,
                    },
                );
            }
            Ok(ordered) => {
                multi.insert(
                    session_id.to_owned(),
                    ValidatedBranches {
                        branches: ordered,
                        ended,
                    },
                );
            }
            Err(reason) => {
                tracing::warn!(session_id, error = %reason, "Branch summary unavailable for catalog row");
            }
        }
    }
    (resolved, multi)
}

pub(super) fn summarize_branches(
    validated: &ValidatedBranches,
    root: &RootBranchFacts,
) -> Option<BranchSummary> {
    if root.default_corrupt {
        return None;
    }
    let by_id: HashMap<&str, &StoredBranch> = validated
        .branches
        .iter()
        .map(|branch| (branch.info.id.as_str(), branch))
        .collect();
    let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
    for branch in &validated.branches {
        if let Some(parent) = branch.info.parent.as_deref() {
            children
                .entry(parent)
                .or_default()
                .push(branch.info.id.as_str());
        }
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Status {
        Open,
        Ended,
        Excluded,
    }
    let mut statuses: HashMap<&str, Status> = HashMap::with_capacity(validated.branches.len());
    statuses.insert(ROOT_BRANCH_ID, Status::Open);
    let mut queue = VecDeque::from([ROOT_BRANCH_ID]);
    let mut branch_count = 1u64;
    let mut open_branch_count = 1u64;
    while let Some(parent_id) = queue.pop_front() {
        let parent_status = statuses[parent_id];
        let Some(kids) = children.get(parent_id) else {
            continue;
        };
        for &child_id in kids {
            let branch = by_id[child_id];
            let status = match parent_status {
                Status::Excluded => Status::Excluded,
                Status::Open | Status::Ended => {
                    if branch.sequence == 0 {
                        let copied_from_fork = parent_id == ROOT_BRANCH_ID
                            && branch
                                .info
                                .create_anchor
                                .zip(root.forked_at)
                                .is_some_and(|(anchor, forked)| anchor < forked);
                        if copied_from_fork {
                            let failed = root.failed_children.as_ref()?;
                            if failed.contains(child_id) {
                                Status::Excluded
                            } else {
                                Status::Ended
                            }
                        } else {
                            Status::Excluded
                        }
                    } else if parent_status == Status::Ended || validated.ended.contains(child_id) {
                        Status::Ended
                    } else {
                        Status::Open
                    }
                }
            };
            match status {
                Status::Open => {
                    branch_count += 1;
                    open_branch_count += 1;
                }
                Status::Ended => {
                    branch_count += 1;
                }
                Status::Excluded => {}
            }
            statuses.insert(child_id, status);
            queue.push_back(child_id);
        }
    }
    let default_branch_id = root
        .default_branch
        .as_deref()
        .filter(|id| statuses.get(*id) == Some(&Status::Open))
        .unwrap_or(ROOT_BRANCH_ID)
        .to_owned();
    Some(BranchSummary {
        default_branch_id,
        branch_count,
        open_branch_count,
        has_branches: branch_count > 1,
    })
}

pub(super) fn needs_failed_children_check(
    validated: &ValidatedBranches,
    forked_at: Option<u64>,
) -> bool {
    let Some(forked_at) = forked_at else {
        return false;
    };
    validated.branches.iter().any(|branch| {
        branch.sequence == 0
            && branch.info.parent.as_deref() == Some(ROOT_BRANCH_ID)
            && branch
                .info
                .create_anchor
                .is_some_and(|anchor| anchor < forked_at)
    })
}

fn attach_sqlite_branch_summaries(
    connection: &Connection,
    sessions: &mut [SessionSummary],
) -> Result<()> {
    let session_ids: Vec<&str> = sessions
        .iter()
        .map(|summary| summary.session.session_id.as_str())
        .collect();
    let encoded_ids = serde_json::to_string(&session_ids).map_err(error)?;
    let mut statement = connection
        .prepare_cached(
            "SELECT b.session_id, b.branch_id, b.info, b.sequence, \
             CASE WHEN b.branch_id = 'main' THEN 0 ELSE EXISTS(\
                 SELECT 1 FROM timeline_events e INDEXED BY timeline_events_by_kind \
                 WHERE e.session_id = b.session_id AND e.branch_id = b.branch_id \
                 AND e.kind = 'branch/end'\
             ) END \
             FROM timeline_branches b \
             WHERE b.session_id IN (SELECT value FROM json_each(?1))",
        )
        .map_err(error)?;
    let mut rows = statement.query([&encoded_ids]).map_err(error)?;
    let mut grouped: HashMap<String, (BTreeMap<String, StoredBranch>, HashSet<String>)> =
        HashMap::with_capacity(session_ids.len());
    let mut corrupt = HashSet::new();
    while let Some(row) = rows.next().map_err(error)? {
        let session_id: String = row.get(0).map_err(error)?;
        if corrupt.contains(&session_id) {
            continue;
        }
        let branch_id: String = row.get(1).map_err(error)?;
        let info_text: String = row.get(2).map_err(error)?;
        let sequence = match read_sequence(row, 3) {
            Ok(sequence) => sequence,
            Err(reason) => {
                tracing::warn!(session_id = %session_id, error = %reason, "Branch summary unavailable for catalog row");
                corrupt.insert(session_id);
                continue;
            }
        };
        let has_end = row.get::<_, i64>(4).map_err(error)? != 0;
        let info = match serde_json::from_str::<BranchRecord>(&info_text) {
            Ok(info) if info.id == branch_id => info,
            Ok(_) => {
                tracing::warn!(session_id = %session_id, "Branch summary unavailable for catalog row: branch directory identity mismatch");
                corrupt.insert(session_id);
                continue;
            }
            Err(reason) => {
                tracing::warn!(session_id = %session_id, error = %reason, "Branch summary unavailable for catalog row");
                corrupt.insert(session_id);
                continue;
            }
        };
        let entry = grouped.entry(session_id).or_default();
        if has_end {
            entry.1.insert(branch_id.clone());
        }
        entry.0.insert(branch_id, StoredBranch { info, sequence });
    }
    drop(rows);
    drop(statement);

    let (mut resolved, multi) =
        partition_branch_directories(session_ids.iter().copied(), grouped, &corrupt);

    if !multi.is_empty() {
        let multi_ids: Vec<&str> = multi.keys().map(String::as_str).collect();
        let encoded_multi_ids = serde_json::to_string(&multi_ids).map_err(error)?;
        let mut default_facts: HashMap<String, (u64, Option<String>, bool)> = HashMap::new();
        let mut forked_at_by_session: HashMap<String, u64> = HashMap::new();
        let mut root_stmt = connection
            .prepare_cached(
                "WITH target_ids(session_id) AS (SELECT value FROM json_each(?1)), \
                 latest AS (\
                     SELECT e.session_id, e.kind, MAX(e.sequence) AS sequence \
                     FROM target_ids t \
                     JOIN timeline_events e INDEXED BY timeline_events_by_kind \
                       ON e.session_id = t.session_id AND e.branch_id = 'main' \
                      AND e.kind IN ('branch/default', 'session/forked') \
                     GROUP BY e.session_id, e.kind\
                 ) \
                 SELECT l.session_id, l.kind, l.sequence, \
                        CASE WHEN l.kind = 'branch/default' \
                                  AND json_valid(e.body) \
                                  AND json_type(e.body, '$.record.event.data.branch') = 'text' \
                             THEN json_extract(e.body, '$.record.event.data.branch') END, \
                        CASE WHEN l.kind = 'branch/default' \
                                  AND (NOT json_valid(e.body) \
                                       OR json_type(e.body, '$.record.event.data.branch') != 'text') \
                             THEN 1 ELSE 0 END \
                 FROM latest l \
                 JOIN timeline_events e \
                   ON e.session_id = l.session_id AND e.branch_id = 'main' AND e.sequence = l.sequence",
            )
            .map_err(error)?;
        let mut rows = root_stmt.query([&encoded_multi_ids]).map_err(error)?;
        while let Some(row) = rows.next().map_err(error)? {
            let session_id: String = row.get(0).map_err(error)?;
            let kind: String = row.get(1).map_err(error)?;
            let sequence = read_sequence(row, 2).map_err(error)?;
            if kind == "branch/default" {
                let target: Option<String> = row.get(3).map_err(error)?;
                let is_corrupt = row.get::<_, i64>(4).map_err(error)? != 0;
                default_facts.insert(session_id, (sequence, target, is_corrupt));
            } else if kind == "session/forked" {
                forked_at_by_session.insert(session_id, sequence);
            }
        }
        drop(rows);
        drop(root_stmt);

        let mut facts_by_session: HashMap<String, RootBranchFacts> =
            HashMap::with_capacity(multi.len());
        let mut check_failed_ids: Vec<&str> = Vec::new();
        for (session_id, validated) in &multi {
            let forked_at = forked_at_by_session.remove(session_id);
            let mut facts = RootBranchFacts {
                forked_at,
                ..RootBranchFacts::default()
            };
            if let Some((default_seq, target, is_corrupt)) = default_facts.remove(session_id)
                && forked_at.is_none_or(|fork_seq| default_seq > fork_seq)
            {
                if is_corrupt {
                    facts.default_corrupt = true;
                } else {
                    facts.default_branch = target;
                }
            }
            if !facts.default_corrupt && needs_failed_children_check(validated, facts.forked_at) {
                facts.failed_children = Some(HashSet::new());
                check_failed_ids.push(session_id.as_str());
            }
            facts_by_session.insert(session_id.clone(), facts);
        }

        if !check_failed_ids.is_empty() {
            let encoded_failed_ids = serde_json::to_string(&check_failed_ids).map_err(error)?;
            let mut failed_stmt = connection
                .prepare_cached(
                    "SELECT session_id, \
                            CASE WHEN json_valid(body) AND json_type(body, '$.record.event.data.branch') = 'text' \
                                 THEN json_extract(body, '$.record.event.data.branch') END, \
                            CASE WHEN NOT json_valid(body) OR json_type(body, '$.record.event.data.branch') != 'text' \
                                 THEN 1 ELSE 0 END \
                     FROM timeline_events INDEXED BY timeline_events_by_kind \
                     WHERE session_id IN (SELECT value FROM json_each(?1)) \
                       AND branch_id = 'main' AND kind = 'branch/create-failed'",
                )
                .map_err(error)?;
            let mut rows = failed_stmt.query([&encoded_failed_ids]).map_err(error)?;
            while let Some(row) = rows.next().map_err(error)? {
                let session_id: String = row.get(0).map_err(error)?;
                let target: Option<String> = row.get(1).map_err(error)?;
                let is_corrupt = row.get::<_, i64>(2).map_err(error)? != 0;
                if let Some(facts) = facts_by_session.get_mut(&session_id) {
                    if is_corrupt {
                        facts.failed_children = None;
                    } else if let (Some(failed), Some(branch)) =
                        (facts.failed_children.as_mut(), target)
                    {
                        failed.insert(branch);
                    }
                }
            }
        }

        for (session_id, validated) in &multi {
            let facts = facts_by_session
                .get(session_id)
                .expect("multi session facts");
            if let Some(summary) = summarize_branches(validated, facts) {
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

pub(super) struct CatalogWindow {
    pub sessions: Vec<SessionSummary>,
    pub fetched: usize,
    pub last: Option<(u64, String)>,
}

impl CatalogWindow {
    fn finish(self, limit: Option<usize>, digest: &str) -> Result<CatalogResult> {
        let Self {
            mut sessions,
            fetched,
            last,
        } = self;
        let mut next_cursor = None;
        if let Some(limit) = limit.filter(|limit| fetched > *limit) {
            let boundary = if sessions.len() > limit {
                sessions.truncate(limit);
                None
            } else {
                last
            };
            if let Some((time, id)) = boundary.or_else(|| {
                sessions
                    .last()
                    .map(|s| (s.updated_at, s.session.session_id.clone()))
            }) {
                next_cursor = Some(
                    URL_SAFE_NO_PAD.encode(serde_json::to_vec(&(time, id, digest)).map_err(error)?),
                );
            }
        }
        Ok(CatalogResult {
            sessions,
            next_cursor,
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{
        ServerConfig, connection::ConnectionHub, connection::Entry, serve, storage::SqliteStorage,
    };
    use dim_agent_runtime::{AgentBuilder, AgentConfig};
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{Value, json};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::Duration;
    use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, tungstenite::Message};

    type Wire = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

    async fn send(wire: &mut Wire, id: u64, method: &str, params: Value) {
        wire.send(Message::Text(
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    }

    async fn response(wire: &mut Wire, id: u64) -> Value {
        loop {
            let frame = wire.next().await.unwrap().unwrap();
            let value: Value = serde_json::from_str(&frame.into_text().unwrap()).unwrap();
            if value["id"] == id {
                return value;
            }
        }
    }

    async fn connect(address: std::net::SocketAddr) -> Wire {
        let mut wire = tokio_tungstenite::connect_async(format!("ws://{address}/ws"))
            .await
            .unwrap()
            .0;
        send(
            &mut wire,
            1,
            "hello",
            json!({"protocolVersion":3,"clientKind":"other"}),
        )
        .await;
        assert!(
            response(&mut wire, 1).await["result"]["features"]
                .as_array()
                .unwrap()
                .contains(&json!("session.catalog.cancel"))
        );
        wire
    }

    async fn wait_until_disconnected(hub: &ConnectionHub) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while hub.counts(Entry::Bare) > 0 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the disconnected client's connection is still open"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn catalog_cancellation_interrupts_running_sql_and_preserves_following_writes() {
        let directory =
            std::env::temp_dir().join(format!("dim-catalog-cancel-{}", uuid::Uuid::new_v4()));
        let mut builder = AgentBuilder::new(AgentConfig::default());
        dim_agent_capabilities::defaults::mock_hosts(&mut builder);
        dim_agent_capabilities::defaults::install(&mut builder);
        let server = serve(
            builder,
            ServerConfig {
                database_path: Some(directory.join("store.sqlite")),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let address = server.websocket_address.unwrap();
        let mut wire = connect(address).await;
        send(
            &mut wire,
            2,
            "session.create",
            json!({"cwd":std::env::temp_dir()}),
        )
        .await;
        let created = response(&mut wire, 2).await;
        let seed = created["result"]["sessionId"]
            .as_str()
            .expect("a native Session")
            .to_owned();
        drop(wire);
        let database = server.root.get::<SqliteStorage>().unwrap();
        let hub = server.root.get::<ConnectionHub>().unwrap();
        database.run(move |connection| {
            let tx = connection.transaction().map_err(error)?;
            for index in 0..2300 {
                let id = format!("catalog-{index:04}");
                tx.execute("INSERT INTO agent_sessions (session_id, config, created_at_ms, leader_session_id) SELECT ?1, config, created_at_ms, leader_session_id FROM agent_sessions WHERE session_id=?2", params![id,seed]).map_err(error)?;
                tx.execute("INSERT INTO session_owners SELECT ?1,agent_id,protocol_version FROM session_owners WHERE session_id=?2", params![id,seed]).map_err(error)?;
                tx.execute("INSERT INTO timeline_branches VALUES (?1,'main','{\"id\":\"main\"}',0)", [&id]).map_err(error)?;
                create(&tx, &id)?;
            }
            tx.commit().map_err(error)
        }).await.unwrap();

        for disconnect in [false, true] {
            let (entered, ready) = tokio::sync::oneshot::channel();
            let (release, blocked) = std::sync::mpsc::channel();
            let calls = Arc::new(AtomicUsize::new(0));
            let entered = Arc::new(std::sync::Mutex::new(Some(entered)));
            let blocked = Arc::new(std::sync::Mutex::new(blocked));
            let hook = (entered.clone(), blocked.clone(), calls.clone());
            database
                .run_read(move |connection| {
                    let (entered, blocked, observed) = hook;
                    connection
                        .create_scalar_function(
                            "catalog_fold",
                            1,
                            rusqlite::functions::FunctionFlags::SQLITE_UTF8,
                            move |ctx| {
                                observed.fetch_add(1, Ordering::SeqCst);
                                if let Some(entered) = entered.lock().unwrap().take() {
                                    let _ = entered.send(());
                                    blocked
                                        .lock()
                                        .unwrap()
                                        .recv_timeout(Duration::from_secs(10))
                                        .expect("the running SQL is released");
                                }
                                Ok(ctx
                                    .get::<Option<String>>(0)?
                                    .map(|text| text.to_lowercase()))
                            },
                        )
                        .map_err(error)
                })
                .await
                .unwrap();
            let mut wire = connect(address).await;
            send(
                &mut wire,
                2,
                "session.catalog",
                json!({"query":"no such catalog row"}),
            )
            .await;
            tokio::time::timeout(Duration::from_secs(10), ready)
                .await
                .unwrap()
                .unwrap();
            let mut wire = if disconnect {
                drop(wire);
                wait_until_disconnected(&hub).await;
                None
            } else {
                send(
                    &mut wire,
                    3,
                    "session.catalog.cancel",
                    json!({"requestId":2.0}),
                )
                .await;
                assert_eq!(response(&mut wire, 3).await["result"], json!({}));
                Some(wire)
            };
            let writing = database.run(|connection| {
                connection.execute("UPDATE session_catalog SET preview='write after cancellation' WHERE session_id='catalog-0000'", []).map_err(error)
            });
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(10), writing)
                    .await
                    .expect("a write does not wait for the catalog read")
                    .unwrap(),
                1
            );
            release.send(()).unwrap();
            assert!(
                calls.load(Ordering::SeqCst) < 2300,
                "cancellation interrupted the scan before it visited every Session"
            );
            if let Some(wire) = &mut wire {
                let reply = response(wire, 2).await;
                assert_eq!(reply["error"]["data"]["appError"], "cancelled", "{reply}");
                send(wire, 4, "session.catalog.cancel", json!({"requestId":2})).await;
                assert_eq!(response(wire, 4).await["result"], json!({}));
                send(
                    wire,
                    5,
                    "session.catalog",
                    json!({"query":"write after cancellation"}),
                )
                .await;
                let page = response(wire, 5).await;
                assert_eq!(
                    page["result"]["sessions"].as_array().unwrap().len(),
                    1,
                    "{page}"
                );
            }
        }
        server.shutdown();
        server.join().await.unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn catalog_skips_a_session_whose_config_cannot_be_decoded() {
        let directory =
            std::env::temp_dir().join(format!("dim-catalog-bad-{}", uuid::Uuid::new_v4()));
        let mut builder = AgentBuilder::new(AgentConfig::default());
        dim_agent_capabilities::defaults::mock_hosts(&mut builder);
        dim_agent_capabilities::defaults::install(&mut builder);
        let server = serve(
            builder,
            ServerConfig {
                database_path: Some(directory.join("store.sqlite")),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let address = server.websocket_address.unwrap();
        let mut wire = connect(address).await;
        send(
            &mut wire,
            2,
            "session.create",
            json!({"cwd":std::env::temp_dir()}),
        )
        .await;
        let good = response(&mut wire, 2).await["result"]["sessionId"]
            .as_str()
            .unwrap()
            .to_owned();
        send(
            &mut wire,
            3,
            "session.create",
            json!({"cwd":std::env::temp_dir()}),
        )
        .await;
        let bad = response(&mut wire, 3).await["result"]["sessionId"]
            .as_str()
            .unwrap()
            .to_owned();
        drop(wire);
        let database = server.root.get::<SqliteStorage>().unwrap();
        let corrupt = bad.clone();
        database
            .run(move |connection| {
                connection
                    .execute(
                        "UPDATE agent_sessions SET config='not json' WHERE session_id=?1",
                        [&corrupt],
                    )
                    .map_err(error)?;
                Ok(())
            })
            .await
            .unwrap();

        let mut wire = connect(address).await;
        send(&mut wire, 4, "session.catalog", json!({"limit":50})).await;
        let catalog = response(&mut wire, 4).await;
        let ids: Vec<&str> = catalog["result"]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|summary| summary["sessionId"].as_str().unwrap())
            .collect();
        assert!(ids.contains(&good.as_str()), "{catalog}");
        assert!(!ids.contains(&bad.as_str()), "{catalog}");

        send(&mut wire, 5, "session.summaries", json!({})).await;
        let summaries = response(&mut wire, 5).await;
        let ids: Vec<&str> = summaries["result"]
            .as_array()
            .unwrap()
            .iter()
            .map(|summary| summary["sessionId"].as_str().unwrap())
            .collect();
        assert!(ids.contains(&good.as_str()), "{summaries}");
        assert!(!ids.contains(&bad.as_str()), "{summaries}");

        server.shutdown();
        server.join().await.unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn catalog_pages_past_a_session_that_cannot_be_decoded() {
        let directory =
            std::env::temp_dir().join(format!("dim-catalog-page-{}", uuid::Uuid::new_v4()));
        let mut builder = AgentBuilder::new(AgentConfig::default());
        dim_agent_capabilities::defaults::mock_hosts(&mut builder);
        dim_agent_capabilities::defaults::install(&mut builder);
        let server = serve(
            builder,
            ServerConfig {
                database_path: Some(directory.join("store.sqlite")),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let address = server.websocket_address.unwrap();
        let mut wire = connect(address).await;
        let mut sessions = Vec::new();
        for (id, time) in [(2u64, 100u64), (3, 200), (4, 300), (5, 400)] {
            send(
                &mut wire,
                id,
                "session.create",
                json!({"cwd":std::env::temp_dir()}),
            )
            .await;
            let session = response(&mut wire, id).await["result"]["sessionId"]
                .as_str()
                .unwrap()
                .to_owned();
            sessions.push((session, time));
        }
        drop(wire);
        let database = server.root.get::<SqliteStorage>().unwrap();
        let corrupt = sessions[3].0.clone();
        let times = sessions.clone();
        database
            .run(move |connection| {
                for (session, time) in &times {
                    connection
                        .execute(
                            "UPDATE session_catalog SET updated_at_ms=?2 WHERE session_id=?1",
                            params![session, *time as i64],
                        )
                        .map_err(error)?;
                }
                connection
                    .execute(
                        "UPDATE agent_sessions SET config='not json' WHERE session_id=?1",
                        [&corrupt],
                    )
                    .map_err(error)?;
                Ok(())
            })
            .await
            .unwrap();

        let mut wire = connect(address).await;
        send(&mut wire, 10, "session.catalog", json!({"limit":2})).await;
        let first = response(&mut wire, 10).await;
        let page: Vec<&str> = first["result"]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|summary| summary["sessionId"].as_str().unwrap())
            .collect();
        assert_eq!(
            page,
            vec![sessions[2].0.as_str(), sessions[1].0.as_str()],
            "{first}"
        );
        let cursor = first["result"]["nextCursor"]
            .as_str()
            .expect("a full window has a cursor");
        send(
            &mut wire,
            11,
            "session.catalog",
            json!({"limit":2,"cursor":cursor}),
        )
        .await;
        let second = response(&mut wire, 11).await;
        let page: Vec<&str> = second["result"]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|summary| summary["sessionId"].as_str().unwrap())
            .collect();
        assert_eq!(page, vec![sessions[0].0.as_str()], "{second}");
        assert!(second["result"]["nextCursor"].is_null(), "{second}");

        server.shutdown();
        server.join().await.unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn catalog_pages_across_malformed_config_unavailable_branch_and_childless() {
        let directory =
            std::env::temp_dir().join(format!("dim-catalog-branch-page-{}", uuid::Uuid::new_v4()));
        let mut builder = AgentBuilder::new(AgentConfig::default());
        dim_agent_capabilities::defaults::mock_hosts(&mut builder);
        dim_agent_capabilities::defaults::install(&mut builder);
        let server = serve(
            builder,
            ServerConfig {
                database_path: Some(directory.join("store.sqlite")),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let address = server.websocket_address.unwrap();
        let mut wire = connect(address).await;
        let mut sessions = Vec::new();
        for (id, time) in [(2u64, 100u64), (3, 200), (4, 300), (5, 400)] {
            send(
                &mut wire,
                id,
                "session.create",
                json!({"cwd":std::env::temp_dir()}),
            )
            .await;
            let session = response(&mut wire, id).await["result"]["sessionId"]
                .as_str()
                .unwrap()
                .to_owned();
            sessions.push((session, time));
        }
        drop(wire);
        server.shutdown();
        server.join().await.unwrap();

        let malformed_config = sessions[3].0.clone();
        let unavailable_branch = sessions[2].0.clone();
        let childless = sessions[1].0.clone();
        let next_page = sessions[0].0.clone();
        {
            let connection = Connection::open(directory.join("store.sqlite")).unwrap();
            for (session, time) in &sessions {
                connection
                    .execute(
                        "UPDATE session_catalog SET updated_at_ms=?2 WHERE session_id=?1",
                        params![session, *time as i64],
                    )
                    .unwrap();
            }
            connection
                .execute(
                    "UPDATE agent_sessions SET config='not json' WHERE session_id=?1",
                    [&malformed_config],
                )
                .unwrap();
            connection
                .execute(
                    "UPDATE timeline_branches SET info='not json' WHERE session_id=?1 AND branch_id='main'",
                    [&unavailable_branch],
                )
                .unwrap();
        }

        let mut builder = AgentBuilder::new(AgentConfig::default());
        dim_agent_capabilities::defaults::mock_hosts(&mut builder);
        dim_agent_capabilities::defaults::install(&mut builder);
        let server = serve(
            builder,
            ServerConfig {
                database_path: Some(directory.join("store.sqlite")),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let address = server.websocket_address.unwrap();
        let mut wire = connect(address).await;

        send(&mut wire, 10, "session.catalog", json!({"limit":2})).await;
        let first = response(&mut wire, 10).await;
        let first_rows = first["result"]["sessions"].as_array().unwrap();
        let first_ids: Vec<&str> = first_rows
            .iter()
            .map(|summary| summary["sessionId"].as_str().unwrap())
            .collect();
        assert_eq!(
            first_ids,
            vec![unavailable_branch.as_str(), childless.as_str()],
            "{first}"
        );
        assert!(
            first_rows[0].get("branches").is_none(),
            "listable row with unreadable branch metadata omits branches: {first}"
        );
        assert_eq!(
            first_rows[1]["branches"],
            json!({
                "defaultBranchId": "main",
                "branchCount": 1,
                "openBranchCount": 1,
                "hasBranches": false
            }),
            "{first}"
        );

        let cursor = first["result"]["nextCursor"]
            .as_str()
            .expect("a full page returns a cursor");
        send(
            &mut wire,
            11,
            "session.catalog",
            json!({"limit":2,"cursor":cursor}),
        )
        .await;
        let second = response(&mut wire, 11).await;
        let second_rows = second["result"]["sessions"].as_array().unwrap();
        let second_ids: Vec<&str> = second_rows
            .iter()
            .map(|summary| summary["sessionId"].as_str().unwrap())
            .collect();
        assert_eq!(second_ids, vec![next_page.as_str()], "{second}");
        assert_eq!(
            second_rows[0]["branches"],
            json!({
                "defaultBranchId": "main",
                "branchCount": 1,
                "openBranchCount": 1,
                "hasBranches": false
            }),
            "{second}"
        );
        assert!(second["result"]["nextCursor"].is_null(), "{second}");

        send(&mut wire, 12, "session.summaries", json!({})).await;
        let summaries = response(&mut wire, 12).await;
        let summary_rows = summaries["result"].as_array().unwrap();
        let summary_ids: Vec<&str> = summary_rows
            .iter()
            .map(|summary| summary["sessionId"].as_str().unwrap())
            .collect();
        assert_eq!(
            summary_ids,
            vec![
                unavailable_branch.as_str(),
                childless.as_str(),
                next_page.as_str(),
            ],
            "{summaries}"
        );
        assert!(summary_rows[0].get("branches").is_none(), "{summaries}");
        assert_eq!(
            summary_rows[1]["branches"],
            json!({
                "defaultBranchId": "main",
                "branchCount": 1,
                "openBranchCount": 1,
                "hasBranches": false
            }),
            "{summaries}"
        );

        server.shutdown();
        server.join().await.unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn thread_reference_targets_avoids_timeline_events_for_live_and_single_branch_sessions() {
        let directory = std::env::temp_dir().join(format!(
            "dim-thread-ref-authorizer-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let db_path = directory.join("store.sqlite");
        let storage = SqliteStorage::open(db_path.clone()).unwrap();
        storage
            .run(|conn| {
                let tx = conn.transaction().map_err(error)?;
                tx.execute(
                    "INSERT INTO agents (agent_id, profile, is_default) VALUES ('default', '{}', 1)",
                    [],
                )
                .map_err(error)?;
                let config = r#"{"cwd":"/work","model":{"providerId":"p","modelId":"m"}}"#;
                for (id, branches) in [
                    ("s-single", vec![("main", 7i64)]),
                    ("s-multi-main", vec![("main", 5), ("side", 12)]),
                    (
                        "s-multi-switched",
                        vec![("main", 12), ("side-old", 14), ("side", 19)],
                    ),
                    ("s-multi-forked", vec![("main", 6), ("side", 19)]),
                ] {
                    tx.execute(
                        "INSERT INTO agent_sessions (session_id, config, created_at_ms, origin) VALUES (?1, ?2, 1000, 'client')",
                        params![id, config],
                    )
                    .map_err(error)?;
                    tx.execute(
                        "INSERT INTO session_owners (session_id, agent_id, protocol_version) VALUES (?1, 'default', 4)",
                        [id],
                    )
                    .map_err(error)?;
                    tx.execute(
                        "INSERT INTO session_catalog (session_id, updated_at_ms, preview, cwd) VALUES (?1, 1000, 'hello', '/work')",
                        [id],
                    )
                    .map_err(error)?;
                    for (branch, seq) in branches {
                        let info = format!(r#"{{"id":"{branch}"}}"#);
                        tx.execute(
                            "INSERT INTO timeline_branches (session_id, branch_id, info, sequence) VALUES (?1, ?2, ?3, ?4)",
                            params![id, branch, info, seq],
                        )
                        .map_err(error)?;
                    }
                }
                for (id, hash_byte) in [("s-single", 1u8), ("s-multi-switched", 2u8)] {
                    let hash = vec![hash_byte; 32];
                    tx.execute(
                        "INSERT INTO timeline_content (session_id, hash, kind, body) VALUES (?1, ?2, 'messages', '{\"text\":\"secret conversation payload\"}')",
                        params![id, hash],
                    )
                    .map_err(error)?;
                }
                tx.execute(
                    "INSERT INTO timeline_events (session_id, branch_id, sequence, last_sequence, batch_end, kind, body, uuid_id) \
                     VALUES ('s-single', 'main', 1, 1, 1, 'input/message', '{\"text\":\"single conversation\"}', 0), \
                            ('s-single', 'main', 2, 2, 2, 'text', '{\"delta\":\"single reply\"}', 0)",
                    [],
                )
                .map_err(error)?;
                tx.execute(
                    "INSERT INTO timeline_events (session_id, branch_id, sequence, last_sequence, batch_end, kind, body, uuid_id) \
                     VALUES ('s-multi-switched', 'main', 1, 1, 1, 'input/message', '{\"text\":\"first user prompt\"}', 0), \
                            ('s-multi-switched', 'main', 2, 2, 2, 'text', '{\"delta\":\"first reply\"}', 0), \
                            ('s-multi-switched', 'main', 3, 3, 3, 'branch/default', '{\"record\":{\"event\":{\"data\":{\"branch\":\"side-old\"}}}}', 0), \
                            ('s-multi-switched', 'main', 4, 4, 4, 'input/message', '{\"text\":\"mid conversation\"}', 0), \
                            ('s-multi-switched', 'main', 5, 5, 5, 'compaction/summary', '{\"summary\":\"older summary\"}', 0), \
                            ('s-multi-switched', 'main', 8, 8, 8, 'branch/default', '{\"record\":{\"event\":{\"data\":{\"branch\":\"side\"}}}}', 0), \
                            ('s-multi-switched', 'main', 11, 11, 11, 'input/message', '{\"record\":{\"event\":{\"data\":{\"branch\":\"side-old\"}}}}', 0), \
                            ('s-multi-switched', 'side', 19, 19, 19, 'text', '{\"delta\":\"latest side reply\"}', 0)",
                    [],
                )
                .map_err(error)?;
                tx.execute(
                    "INSERT INTO timeline_events (session_id, branch_id, sequence, last_sequence, batch_end, kind, body, uuid_id) \
                     VALUES ('s-multi-forked', 'main', 3, 3, 3, 'branch/default', '{\"record\":{\"event\":{\"data\":{\"branch\":\"side\"}}}}', 0), \
                            ('s-multi-forked', 'main', 4, 4, 4, 'session/forked', '{}', 0)",
                    [],
                )
                .map_err(error)?;
                tx.commit().map_err(error)
            })
            .await
            .unwrap();
        storage.close().await.unwrap();

        let record_reads = |ids: &[String], live_ids: &HashSet<String>| {
            let mut conn = Connection::open(&db_path).unwrap();
            let trace = Arc::new(std::sync::Mutex::new(ThreadLookupReadTrace::default()));
            let result = read_thread_reference_targets_sqlite(
                &mut conn,
                ids,
                4,
                &["default".to_owned()],
                live_ids,
                Some(&trace),
            )
            .unwrap();
            let snapshot = trace.lock().unwrap().clone();
            (result, snapshot)
        };

        let live_set = HashSet::from(["s-multi-switched".to_owned()]);
        let (live_res, live_trace) = record_reads(&["s-multi-switched".to_owned()], &live_set);
        assert!(live_res.contains_key("s-multi-switched"));
        assert!(
            !live_trace.reads.iter().any(|(t, _)| t == "timeline_events"
                || t == "timeline_branches"
                || t == "timeline_content"),
            "live target must read zero timeline tables: {:?}",
            live_trace.reads
        );
        assert!(live_trace.body_lookups.is_empty());

        let empty = HashSet::new();
        let (single_res, single_trace) = record_reads(&["s-single".to_owned()], &empty);
        assert_eq!(single_res["s-single"].default_branch_id, "main");
        assert_eq!(single_res["s-single"].as_of, 7);
        assert!(
            !single_trace
                .reads
                .iter()
                .any(|(t, _)| t == "timeline_events" || t == "timeline_content"),
            "unloaded single-branch target must read zero timeline_events or timeline_content: {:?}",
            single_trace.reads
        );
        assert!(single_trace.body_lookups.is_empty());

        let (multi_main_res, multi_main_trace) = record_reads(&["s-multi-main".to_owned()], &empty);
        assert_eq!(multi_main_res["s-multi-main"].default_branch_id, "main");
        assert_eq!(multi_main_res["s-multi-main"].as_of, 5);
        assert!(
            !multi_main_trace
                .reads
                .iter()
                .any(|(t, c)| (t == "timeline_events" && c == "body") || t == "timeline_content"),
            "unloaded multi-branch without branch/default must not read timeline_events.body or timeline_content: {:?}",
            multi_main_trace.reads
        );
        assert!(multi_main_trace.body_lookups.is_empty());

        let (switched_res, switched_trace) = record_reads(&["s-multi-switched".to_owned()], &empty);
        let switched_cols = &switched_trace.reads;
        assert_eq!(switched_res["s-multi-switched"].default_branch_id, "side");
        assert_eq!(switched_res["s-multi-switched"].as_of, 19);
        assert!(
            !switched_cols.iter().any(|(t, _)| t == "timeline_content"),
            "unloaded switched multi-branch target must read zero timeline_content: {switched_cols:?}"
        );
        assert!(
            switched_cols
                .iter()
                .filter(|(t, _)| t == "timeline_events")
                .all(|(_, c)| matches!(
                    c.as_str(),
                    "session_id" | "branch_id" | "kind" | "sequence" | "body"
                )),
            "unloaded switched multi-branch target must only touch covering-index and PK body columns: {switched_cols:?}"
        );
        assert_eq!(
            switched_trace.body_lookups,
            vec![("s-multi-switched".to_owned(), "main".to_owned(), 8)],
            "only the latest branch/default row must be point-looked-up"
        );

        let explain_conn = Connection::open(&db_path).unwrap();
        let probe_plan: Vec<String> = explain_conn
            .prepare(&format!(
                "EXPLAIN QUERY PLAN {SQLITE_THREAD_DEFAULT_PROBE_SQL}"
            ))
            .unwrap()
            .query_map(["s-multi-switched"], |row| row.get(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert!(
            probe_plan
                .iter()
                .filter(|line| line.contains("timeline_events"))
                .count()
                == 2
                && probe_plan
                    .iter()
                    .filter(|line| line.contains("timeline_events"))
                    .all(|line| line.contains("USING COVERING INDEX timeline_events_by_kind")),
            "default probe must use covering index timeline_events_by_kind for both seeks: {probe_plan:?}"
        );
        assert!(
            !probe_plan.iter().any(
                |line| (line.contains("SCAN") && line != "SCAN CONSTANT ROW")
                    || line.contains("TEMP B-TREE")
                    || line.contains("timeline_content")
            ),
            "default probe must not scan tables or sort: {probe_plan:?}"
        );

        let body_plan: Vec<String> = explain_conn
            .prepare(&format!(
                "EXPLAIN QUERY PLAN {SQLITE_THREAD_DEFAULT_BODY_SQL}"
            ))
            .unwrap()
            .query_map(params!["s-multi-switched", 8i64], |row| row.get(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert!(
            body_plan.iter().any(|line| line.contains(
                "SEARCH timeline_events USING INDEX sqlite_autoindex_timeline_events_1 (session_id=? AND branch_id=? AND sequence=?)"
            )),
            "branch/default body lookup must be a primary-key point search: {body_plan:?}"
        );
        assert!(
            !body_plan.iter().any(|line| line.contains("SCAN")
                || line.contains("TEMP B-TREE")
                || line.contains("timeline_content")),
            "branch/default body lookup must not scan or touch timeline_content: {body_plan:?}"
        );
        drop(explain_conn);

        let (forked_res, forked_trace) = record_reads(&["s-multi-forked".to_owned()], &empty);
        assert_eq!(forked_res["s-multi-forked"].default_branch_id, "main");
        assert_eq!(forked_res["s-multi-forked"].as_of, 6);
        assert!(
            !forked_trace
                .reads
                .iter()
                .any(|(t, c)| (t == "timeline_events" && c == "body") || t == "timeline_content"),
            "forked session with older branch/default must not read timeline_events.body or timeline_content: {:?}",
            forked_trace.reads
        );
        assert!(forked_trace.body_lookups.is_empty());

        std::fs::remove_dir_all(directory).unwrap();
    }
}
