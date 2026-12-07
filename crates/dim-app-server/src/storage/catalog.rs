use super::{
    SessionStore, metadata,
    postgres::catalog::Visibility,
    sqlite::error,
    timeline::{Row, SessionBackend, read_sequence, stored_origin},
};
use crate::protocol::{
    Catalog, CatalogResult, SessionInfo, SessionSummary, WorkspaceSummaries,
    WorkspaceSummariesResult, WorkspaceSummary,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use dim_agent_capabilities::host::{CancelledFn, call_until_cancelled};
use dim_agent_runtime::{AgentError, Result};
use dim_agent_types::{
    ContentBlock, EventKind, InputMessageData, ModelId, ROOT_BRANCH_ID, markup::runtime_context,
};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

/// The stored rows a catalog read decodes into a `SessionSummary`: its model id
/// and provider are required fields, and a config that is not JSON yields
/// neither. The catalog query and the workspace aggregate apply the same
/// condition, so a row the catalog skips never moves a count, a time or a page
/// position.
const DECODABLE: &str = "json_valid(s.config) \
     AND json_type(s.config, '$.model.providerId') = 'text' \
     AND json_type(s.config, '$.model.modelId') = 'text'";

/// The ordering a workspace cursor was taken under: every listed workspace's
/// `(latestUpdatedAt, cwd)` in order. If activity, a default-branch move, a
/// close or a delete changes it between pages, a returned workspace can fall
/// behind the boundary; the continuation then asks the client to restart.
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

/// Initializes the catalog after importing a Session's native rows.
/// Call inside the transaction that inserts those rows, before committing.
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

/// Kinds whose presence on `main` is a Session's own activity (issue #1099):
/// a user message, a completed turn, a `branch/create` (it records the branch
/// prompt on the parent) and a `session/forked`. Every other kind — the rest
/// of the branch events, and the `context`, `prompt`, `model`, `step`,
/// `tool`, `approval`, `stop`, `exec`, `permission`, `collaboration` and
/// extension events — is housekeeping, and does not move a Session's activity
/// time. This is the only place the kinds are listed: the writers and the
/// SQL selection build on it.
pub(crate) const ACTIVITY_KINDS: &[&str] = &[
    "input/message",
    "turn/end",
    "branch/create",
    "session/forked",
];

/// Whether `kind` is Session activity: one of [`ACTIVITY_KINDS`], except that
/// an `input/message` without a user message (a host-injected one) is
/// housekeeping.
pub(crate) fn activity(kind: &EventKind) -> bool {
    match kind {
        EventKind::InputMessage(input) => input.user.is_some(),
        other => ACTIVITY_KINDS.contains(&other.key()),
    }
}

/// The SQL selection of the newest activity event on `main`: the kinds of
/// [`ACTIVITY_KINDS`], with the host-injected messages excluded, so the first
/// row of the primary key scan is the answer.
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

/// Rebuilds both catalog columns for `session`: the activity time from
/// `default` and a missing preview from the root. Imports, forks and the
/// backfills need both, whichever line the Session's conversation is on.
pub(super) fn refresh(connection: &Connection, session: &str, default: &str) -> Result<()> {
    refresh_activity(connection, session, default)?;
    refresh_preview(connection, session)
}

/// Rebuilds `session`'s activity time from its most recent activity on
/// `default`, the line its conversation is on (design §5, §14, §15). A line
/// other than the root that has no activity of its own yet is dated by its own
/// opening event: a tool line switched to while its first turn runs is work in
/// progress, not a Session waiting at its creation, and the opening input
/// carries no user, so the activity predicate does not count it. The creation
/// time answers for the root and for a line with no event at all. Writes only
/// `updated_at_ms`. The writer calls it in the transaction that records a
/// `branch/default`, so a move between idle lines leaves the catalog on the
/// new line's own activity at once.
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
        // The same failures the activity read answers: a row that exists but
        // cannot be dated is damaged storage, not a line without an opening.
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

/// The time a catalog row reports for a Session line (session catalog §3.2):
/// its newest activity event, or, while a line other than the root has none,
/// its own opening event. The Session's creation time answers only for the
/// root and for a line with no event at all. The stored rows and a daemon
/// without a store decide here.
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

/// The `create_at` of a stored event row: the newest wire of an activity row's
/// batch, the first wire of an opening row's.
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

/// The Session's creation time: the catalog's date for a line that has no
/// event to date it by.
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

/// Fills `session`'s missing preview from its first user input within the
/// root's first 256 events: the root holds a Session's first words, whatever
/// line its conversation moved to (session catalog §3.3). Writes only
/// `preview`, and only while it is undecided.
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
        // A store that predates the catalog has no row yet; one that has it
        // keeps it, and `refresh` rewrites the derived column (#1099).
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

#[rutis::service(name = "store")]
impl SessionStore {
    /// The Session's last activity from the catalog projection, when its row
    /// exists. One indexed read; the active picker uses it as the Session's
    /// sort time beside the catalog's Recent rows.
    #[rutis::service(skip)]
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

    /// One page of the Session catalog. `cancelled` is called once when the
    /// read starts; when what it returns settles, or fails, the SQL is
    /// interrupted and `Cancelled` returns once the SQL has ended (session
    /// catalog §3.6). A caller that never stops the read returns something
    /// that never settles. A dropped call stops the read too.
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
                        .catalog(request, agent, visibility, cursor, cancel)
                        .await?;
                    return page.finish(limit, &digest);
                }
            };
            let page = timeline.db.run_read_cancellable(cancel, move |connection| {
            let acp_history = request.with_acp_sessions && request.with_acp_history;
            // A named set is sought by the catalog's primary key and only its rows are sorted, so the
            // read costs the set and the page rather than the catalog (#2246). Every other read walks
            // the activity or preview index in page order.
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
                 s.origin, s.leader_session_id \
                 FROM session_catalog c{forced_index} CROSS JOIN agent_sessions s ON s.session_id=c.session_id \
                 CROSS JOIN session_owners o ON o.session_id=c.session_id \
                 CROSS JOIN timeline_branches b ON b.session_id=c.session_id AND b.branch_id='main' \
                 LEFT JOIN session_metadata m ON m.session_id=c.session_id \
                 WHERE o.protocol_version<=?1 AND o.agent_id IN (SELECT value FROM json_each(?2)) \
                 AND (c.session_id NOT IN (SELECT value FROM json_each(?3)){}) \
                 AND ({DECODABLE})",
                if acp_history { " OR s.origin = 'acp'" } else { "" }
            );
            let hosts = serde_json::to_string(&hosts).map_err(error)?.into();
            let closed = serde_json::to_string(&closed).map_err(error)?.into();
            let mut values: Vec<rusqlite::types::Value> =
                vec![i64::from(version).into(), hosts, closed];
            if request.with_preview {
                sql.push_str(if acp_history { " AND (c.preview IS NOT NULL OR s.origin = 'acp')" } else { " AND c.preview IS NOT NULL" });
            }
            if !request.with_internal { sql.push_str(" AND s.origin != 'internal'"); }
            if !request.with_acp_sessions { sql.push_str(" AND s.origin != 'acp'"); }
            if !request.with_automation_sessions { sql.push_str(" AND s.origin != 'automation'"); }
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
                            running: false,
                            attached_clients: 0,
                        },
                        preview: row.get(8).map_err(error)?,
                        updated_at: read_sequence(row, 9).map_err(error)?,
                        // Agents marks the rows this daemon closed; the query
                        // already leaves them out unless it asked for them.
                        closed: false,
                        // Agents fills the source workspace of a managed
                        // worktree once the page is read.
                        source_cwd: None,
                    })
                })();
                match parsed {
                    Ok(summary) => sessions.push(summary),
                    Err(error) => {
                        tracing::error!(session_id=%id, %error, "Invalid Session catalog row");
                    }
                }
            }
            Ok(CatalogWindow { sessions, fetched, last })
        }).await?;
            page.finish(limit, &digest)
        })
        .await
    }

    /// One page of the workspace aggregate (session catalog §3.7): per
    /// workspace the counted Sessions, their non-ACP split, the earliest
    /// creation and the newest activity time, ordered by activity and then
    /// workspace path.
    #[rutis::service(skip)]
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

pub(super) struct CatalogWindow {
    pub sessions: Vec<SessionSummary>,
    pub fetched: usize,
    pub last: Option<(u64, String)>,
}

impl CatalogWindow {
    /// A malformed row still occupies a slot in the SQL window. Continue past
    /// the last fetched row if skipping it left room on the page.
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

    /// Returns once the server has dropped every websocket connection: a
    /// connection cancels its in-flight calls before it leaves the hub.
    async fn wait_until_disconnected(hub: &ConnectionHub) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while hub.entry_count(Entry::Bare) > 0 {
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
}
