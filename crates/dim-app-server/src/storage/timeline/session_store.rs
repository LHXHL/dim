use super::*;
use crate::storage::fork_chain::ForkPoint;

#[derive(Debug, Clone, Copy)]
pub struct TurnWindow {
    pub turn_start: Option<u64>,
    pub window_start: u64,
}

#[derive(Clone)]
pub(in crate::storage) enum SessionBackend {
    Sqlite(Arc<SqliteTimelineStore>),
    Postgres(Arc<PostgresTimelineStore>),
}

pub(in crate::storage) struct OwnershipLock;

pub(in crate::storage) fn retained_marks(
    stored: &str,
    environments: Option<&serde_json::Value>,
    mark_target: Option<&str>,
) -> BTreeSet<String> {
    let stored: serde_json::Value =
        serde_json::from_str(stored).unwrap_or_else(|_| serde_json::json!({}));
    let names = |value: Option<&serde_json::Value>| -> BTreeSet<String> {
        value
            .and_then(|environments| environments.get("envs"))
            .and_then(serde_json::Value::as_object)
            .map(|envs| envs.keys().cloned().collect())
            .unwrap_or_default()
    };
    let listed_before = names(stored.get("environments"));
    let listed_after = names(environments);
    let mut kept: BTreeSet<String> = stored
        .get("onDemandEnvs")
        .and_then(|marks| serde_json::from_value(marks.clone()).ok())
        .unwrap_or_default();
    kept.retain(|target| listed_before.contains(target) && listed_after.contains(target));
    if let Some(target) = mark_target {
        kept.insert(target.to_owned());
    }
    kept
}

pub(in crate::storage) fn serialize_marks(
    marks: BTreeSet<String>,
) -> Result<Option<serde_json::Value>> {
    (!marks.is_empty())
        .then(|| serde_json::to_value(&marks))
        .transpose()
        .map_err(|err| AgentError::Storage(err.to_string()))
}

pub(in crate::storage) fn retained_on_demand_envs(
    stored: &str,
    environments: Option<&serde_json::Value>,
) -> Result<Option<serde_json::Value>> {
    serialize_marks(retained_marks(stored, environments, None))
}

pub(in crate::storage) fn retained_on_demand_envs_for_target(
    stored: &str,
    environments: Option<&serde_json::Value>,
    target: &str,
) -> Result<Option<serde_json::Value>> {
    serialize_marks(retained_marks(stored, environments, Some(target)))
}

pub(in crate::storage) fn write_environment_record(
    connection: &rusqlite::Connection,
    session: &str,
    encoded: Option<&str>,
    marks: Option<&str>,
) -> rusqlite::Result<usize> {
    match (encoded, marks) {
        (Some(encoded), Some(marks)) => connection.execute(
            "UPDATE agent_sessions SET config = json_set(config, '$.environments', json(?2), '$.onDemandEnvs', json(?3)) WHERE session_id = ?1",
            params![session, encoded, marks],
        ),
        (Some(encoded), None) => connection.execute(
            "UPDATE agent_sessions SET config = json_remove(json_set(config, '$.environments', json(?2)), '$.onDemandEnvs') WHERE session_id = ?1",
            params![session, encoded],
        ),
        (None, _) => connection.execute(
            "UPDATE agent_sessions SET config = json_remove(config, '$.environments', '$.onDemandEnvs') WHERE session_id = ?1",
            params![session],
        ),
    }
}

pub(in crate::storage) fn rewrite_marks_immediate(
    connection: &mut rusqlite::Connection,
    session: &str,
    encoded: Option<&str>,
    mark_target: Option<&str>,
) -> Result<()> {
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(error)?;
    let stored: Option<String> = transaction
        .query_row(
            "SELECT config FROM agent_sessions WHERE session_id=?1",
            params![session],
            |row| row.get(0),
        )
        .optional()
        .map_err(error)?;
    let Some(stored) = stored else {
        return Err(AgentError::Closed(session.to_owned()));
    };
    let environments: Option<serde_json::Value> = encoded
        .map(serde_json::from_str)
        .transpose()
        .map_err(|err| AgentError::Storage(err.to_string()))?;
    let marks = serialize_marks(retained_marks(&stored, environments.as_ref(), mark_target))?;
    let marks = marks
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|err| AgentError::Storage(err.to_string()))?;
    let changed = write_environment_record(&transaction, session, encoded, marks.as_deref())
        .map_err(error)?;
    if changed != 1 {
        return Err(AgentError::Closed(session.to_owned()));
    }
    transaction.commit().map_err(error)?;
    Ok(())
}

#[derive(Clone)]
pub struct SessionStore {
    pub(in crate::storage) backend: SessionBackend,
    pub(in crate::storage) binding: Arc<TimelineStoreBinding>,
    pub(in crate::storage) files: files::Files,
    pub(in crate::storage) titles: Titles,
    pub(in crate::storage) ownership: Arc<tokio::sync::Mutex<OwnershipLock>>,
    pub(in crate::storage) deleting: Arc<Mutex<HashSet<PathBuf>>>,
    pub(in crate::storage) grants_revision: Arc<AtomicU64>,
}

pub(in crate::storage) struct Deleting {
    pub(in crate::storage) store: SessionStore,
    pub(in crate::storage) path: PathBuf,
}

pub(crate) enum RemovalError<E> {
    Store(AgentError),
    Step(E),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ArchiveStoreOutcome {
    Archived { archived_at: u64, changed: bool },
    NotFound,
    MemberRefused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnarchiveStoreOutcome {
    Unarchived { changed: bool },
    NotFound,
    MemberRefused,
}

pub(crate) async fn session_protocol_version(
    store: &SessionStore,
    id: &str,
) -> Result<Option<u32>> {
    let id = id.to_owned();
    let sqlite = match &store.backend {
        SessionBackend::Postgres(timeline) => {
            return timeline.db.session_protocol_version(&id).await;
        }
        SessionBackend::Sqlite(timeline) => &timeline.db,
    };
    sqlite
        .run_read(move |connection| {
            let value: Option<i64> = connection
                .query_row(
                    "SELECT protocol_version FROM session_owners WHERE session_id=?1",
                    [&id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(error)?;
            value
                .map(|version| {
                    u32::try_from(version)
                        .map_err(|_| AgentError::Storage("invalid session protocol version".into()))
                })
                .transpose()
        })
        .await
}

pub(crate) async fn all_write_grant_paths(store: &SessionStore) -> Result<Vec<PathBuf>> {
    let sqlite = match &store.backend {
        SessionBackend::Postgres(t) => return t.db.all_write_grant_paths().await,
        SessionBackend::Sqlite(t) => &t.db,
    };
    sqlite
        .run_read(move |connection| {
            let mut query = connection
                .prepare(
                    "SELECT path FROM workspace_grants WHERE mode='write' \
                     UNION \
                     SELECT path FROM session_grants WHERE mode='write'",
                )
                .map_err(error)?;
            let rows = query
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(error)?;
            let mut paths = Vec::new();
            for row in rows {
                paths.push(PathBuf::from(row.map_err(error)?));
            }
            Ok(paths)
        })
        .await
}

pub(crate) async fn session_archived_at(store: &SessionStore, id: &str) -> Result<Option<u64>> {
    let id = id.to_owned();
    let sqlite = match &store.backend {
        SessionBackend::Postgres(timeline) => return timeline.db.archived_at(&id).await,
        SessionBackend::Sqlite(timeline) => &timeline.db,
    };
    sqlite
        .run_read(move |connection| {
            let value: Option<Option<i64>> = connection
                .query_row(
                    "SELECT archived_at_ms FROM agent_sessions WHERE session_id=?1",
                    [&id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(error)?;
            match value.flatten() {
                Some(ms) if ms >= 0 => Ok(Some(ms as u64)),
                Some(_) => Err(AgentError::Storage("negative archived timestamp".into())),
                None => Ok(None),
            }
        })
        .await
}

pub(crate) async fn archive_session(
    store: &SessionStore,
    id: &str,
    now_ms: u64,
) -> Result<ArchiveStoreOutcome> {
    let id = id.to_owned();
    let sqlite = match &store.backend {
        SessionBackend::Postgres(timeline) => {
            return timeline.db.archive_session(&id, now_ms).await;
        }
        SessionBackend::Sqlite(timeline) => &timeline.db,
    };
    let now = i64::try_from(now_ms)
        .map_err(|_| AgentError::InvalidInput("archive timestamp overflow".into()))?;
    sqlite
        .run(move |connection| {
            let existing: Option<(Option<i64>, bool)> = connection
                .query_row(
                    "SELECT archived_at_ms, \
                     coalesce(CASE WHEN json_valid(config) \
                          THEN json_extract(config, '$.collaborationRole') = 'member' END, 0) \
                     FROM agent_sessions WHERE session_id = ?1",
                    [&id],
                    |row| Ok((row.get(0)?, row.get::<_, i64>(1)? != 0)),
                )
                .optional()
                .map_err(error)?;
            let Some((archived_at_ms, is_member)) = existing else {
                return Ok(ArchiveStoreOutcome::NotFound);
            };
            if is_member {
                return Ok(ArchiveStoreOutcome::MemberRefused);
            }
            if let Some(existing) = archived_at_ms {
                if existing < 0 {
                    return Err(AgentError::Storage("negative archived timestamp".into()));
                }
                return Ok(ArchiveStoreOutcome::Archived {
                    archived_at: existing as u64,
                    changed: false,
                });
            }
            connection
                .execute(
                    "UPDATE agent_sessions SET archived_at_ms = ?2 WHERE session_id = ?1",
                    params![id, now],
                )
                .map_err(error)?;
            Ok(ArchiveStoreOutcome::Archived {
                archived_at: now_ms,
                changed: true,
            })
        })
        .await
}

pub(crate) async fn unarchive_session(
    store: &SessionStore,
    id: &str,
) -> Result<UnarchiveStoreOutcome> {
    let id = id.to_owned();
    let sqlite = match &store.backend {
        SessionBackend::Postgres(timeline) => return timeline.db.unarchive_session(&id).await,
        SessionBackend::Sqlite(timeline) => &timeline.db,
    };
    sqlite
        .run(move |connection| {
            let existing: Option<(Option<i64>, bool)> = connection
                .query_row(
                    "SELECT archived_at_ms, \
                     coalesce(CASE WHEN json_valid(config) \
                          THEN json_extract(config, '$.collaborationRole') = 'member' END, 0) \
                     FROM agent_sessions WHERE session_id = ?1",
                    [&id],
                    |row| Ok((row.get(0)?, row.get::<_, i64>(1)? != 0)),
                )
                .optional()
                .map_err(error)?;
            let Some((archived_at_ms, is_member)) = existing else {
                return Ok(UnarchiveStoreOutcome::NotFound);
            };
            if is_member {
                return Ok(UnarchiveStoreOutcome::MemberRefused);
            }
            if archived_at_ms.is_none() {
                return Ok(UnarchiveStoreOutcome::Unarchived { changed: false });
            }
            connection
                .execute(
                    "UPDATE agent_sessions SET archived_at_ms = NULL WHERE session_id = ?1",
                    [&id],
                )
                .map_err(error)?;
            Ok(UnarchiveStoreOutcome::Unarchived { changed: true })
        })
        .await
}

impl Drop for Deleting {
    fn drop(&mut self) {
        self.store
            .deleting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.path);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeUsage {
    pub session_id: String,
    pub subtree: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeDirectoryRecord {
    pub directory: WorktreeDirectory,
    pub last_used_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreparedWorktree {
    pub directory: WorktreeDirectory,
    pub subtree: PathBuf,
    pub source: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeOrigin {
    pub session_id: String,
    pub repository: PathBuf,
    pub root: PathBuf,
    pub source: PathBuf,
}

pub(in crate::storage) fn utf8_path(path: &Path) -> Result<String> {
    path.to_str()
        .map(ToOwned::to_owned)
        .ok_or_else(|| AgentError::InvalidInput("path must be valid UTF-8".into()))
}

impl SessionStore {
    pub fn new(db: Arc<SqliteStorage>, ctx: Ctx, files_root: usize) -> Self {
        let timeline = SqliteTimelineStore::new(db.clone());
        let files = files::Files::new(db, ctx.clone(), files_root, timeline.sweep_files.clone());
        Self::assemble(SessionBackend::Sqlite(timeline), files, ctx)
    }

    pub(in crate::storage) fn with_blob_store(
        db: Arc<SqliteStorage>,
        blob: Arc<dyn crate::storage::BlobStore>,
        ctx: Ctx,
        files_root: usize,
    ) -> Self {
        let timeline = SqliteTimelineStore::new(db.clone());
        let files = files::Files::with_blob_store(
            db,
            blob,
            ctx.clone(),
            files_root,
            timeline.sweep_files.clone(),
        );
        Self::assemble(SessionBackend::Sqlite(timeline), files, ctx)
    }

    pub(in crate::storage) fn with_postgres(
        local: Arc<SqliteStorage>,
        pg: Arc<PostgresStorage>,
        blob: Option<Arc<dyn crate::storage::BlobStore>>,
        ctx: Ctx,
        root: usize,
    ) -> Self {
        let timeline = PostgresTimelineStore::new(pg.clone());
        let files = match blob {
            Some(blob) => files::Files::with_postgres_and_blob_store(
                local,
                pg,
                blob,
                ctx.clone(),
                root,
                timeline.sweep_files.clone(),
            ),
            None => files::Files::with_postgres(
                local,
                pg,
                ctx.clone(),
                root,
                timeline.sweep_files.clone(),
            ),
        };
        Self::assemble(SessionBackend::Postgres(timeline), files, ctx)
    }

    pub(in crate::storage) fn assemble(
        backend: SessionBackend,
        files: files::Files,
        ctx: Ctx,
    ) -> Self {
        let binding = TimelineStoreBinding::new(match &backend {
            SessionBackend::Sqlite(store) => store.clone(),
            SessionBackend::Postgres(store) => store.clone(),
        });
        binding.install(&ctx);
        let titles = Titles::new(ctx);
        Self {
            backend,
            binding,
            files,
            titles,
            ownership: Arc::new(tokio::sync::Mutex::new(OwnershipLock)),
            deleting: Arc::new(Mutex::new(HashSet::new())),
            grants_revision: Arc::new(AtomicU64::new(1)),
        }
    }
    pub fn grants_revision(&self) -> u64 {
        self.grants_revision.load(Ordering::Acquire)
    }
    pub async fn session_config(&self, session_id: &str) -> Result<Option<SessionConfig>> {
        self.timeline_store().session_config(session_id).await
    }
    pub async fn query(
        &self,
        scope: &dim_agent_runtime::TimelineReadScope,
        query: &dim_agent_runtime::QuerySpec,
        page: Option<dim_agent_runtime::QueryPage>,
    ) -> Result<dim_agent_runtime::QueryResult> {
        self.timeline_store()
            .query(scope, query, page.as_ref())
            .await
    }
    pub async fn query_at_head(
        &self,
        key: &dim_agent_runtime::TimelineKey,
        query: &dim_agent_runtime::QuerySpec,
        page: Option<dim_agent_runtime::QueryPage>,
    ) -> Result<dim_agent_runtime::TimelineQueryReply> {
        match &self.backend {
            SessionBackend::Sqlite(timeline) => {
                timeline.query_at_head(key, query, page.as_ref()).await
            }
            SessionBackend::Postgres(timeline) => {
                timeline.query_at_head(key, query, page.as_ref()).await
            }
        }
    }
    pub fn timeline_store(&self) -> Arc<TimelineStoreBinding> {
        self.binding.clone()
    }

    #[cfg(feature = "testing")]
    pub fn file_writer_generation(&self) -> &str {
        self.files.generation()
    }

    #[cfg(feature = "testing")]
    pub fn timeline_diagnostics(&self) -> &SqliteTimelineStore {
        match &self.backend {
            SessionBackend::Sqlite(timeline) => timeline,
            SessionBackend::Postgres(_) => {
                panic!("SQLite diagnostics require a SQLite Session store")
            }
        }
    }
    pub async fn add_grant(
        &self,
        session_id: &str,
        path: PathBuf,
        kind: GrantKind,
        mode: GrantMode,
    ) -> Result<()> {
        let id = session_id.to_owned();
        let path = utf8_path(&path)?;
        let kind = match kind {
            GrantKind::File => "file",
            GrantKind::Dir => "dir",
        };
        let mode = match mode {
            GrantMode::Read => "read",
            GrantMode::Write => "write",
        };
        match &self.backend {
            SessionBackend::Postgres(t) => t.db.add_grant(&id, &path, kind, mode).await?,
            SessionBackend::Sqlite(t) => {
                t.db.run(move |connection| {
                    connection
                        .execute(
                            "INSERT INTO session_grants (session_id, path, kind, mode) VALUES (?1, ?2, ?3, ?4) \
                             ON CONFLICT(session_id, path, kind) DO UPDATE SET \
                             mode=CASE WHEN session_grants.mode='write' THEN 'write' ELSE excluded.mode END",
                            params![id, path, kind, mode],
                        )
                        .map_err(error)?;
                    Ok(())
                })
                .await?;
            }
        }
        self.grants_revision.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }
    pub async fn remove_grant(&self, session_id: &str, path: PathBuf) -> Result<()> {
        let id = session_id.to_owned();
        let path = utf8_path(&path)?;
        match &self.backend {
            SessionBackend::Postgres(t) => t.db.remove_grant(&id, &path).await?,
            SessionBackend::Sqlite(t) => {
                t.db.run(move |connection| {
                    connection
                        .execute(
                            "DELETE FROM session_grants WHERE session_id=?1 AND path=?2",
                            params![id, path],
                        )
                        .map_err(error)?;
                    Ok(())
                })
                .await?;
            }
        }
        self.grants_revision.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }
    pub async fn add_workspace_grant(
        &self,
        workspace_root: PathBuf,
        path: PathBuf,
        kind: GrantKind,
        mode: GrantMode,
    ) -> Result<()> {
        let root = utf8_path(&workspace_root)?;
        let path = utf8_path(&path)?;
        let kind = match kind {
            GrantKind::File => "file",
            GrantKind::Dir => "dir",
        };
        let mode = match mode {
            GrantMode::Read => "read",
            GrantMode::Write => "write",
        };
        let now = i64::try_from(dim_agent_runtime::core::unix_millis())
            .map_err(|e| AgentError::Storage(e.to_string()))?;
        match &self.backend {
            SessionBackend::Postgres(t) => {
                t.db.add_workspace_grant(&root, &path, kind, mode).await?;
            }
            SessionBackend::Sqlite(t) => {
                t.db.run(move |connection| {
                    connection
                        .execute(
                            "INSERT INTO workspace_grants (workspace_root, path, kind, mode, created_at_ms) VALUES (?1, ?2, ?3, ?4, ?5) \
                             ON CONFLICT(workspace_root, path, kind) DO UPDATE SET \
                             mode=CASE WHEN workspace_grants.mode='write' THEN 'write' ELSE excluded.mode END",
                            params![root, path, kind, mode, now],
                        )
                        .map_err(error)?;
                    Ok(())
                })
                .await?;
            }
        }
        self.grants_revision.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }
    pub async fn remove_workspace_grant(
        &self,
        workspace_root: PathBuf,
        path: PathBuf,
    ) -> Result<()> {
        let root = utf8_path(&workspace_root)?;
        let path = utf8_path(&path)?;
        match &self.backend {
            SessionBackend::Postgres(t) => t.db.remove_workspace_grant(&root, &path).await?,
            SessionBackend::Sqlite(t) => {
                t.db.run(move |connection| {
                    connection
                        .execute(
                            "DELETE FROM workspace_grants WHERE workspace_root=?1 AND path=?2",
                            params![root, path],
                        )
                        .map_err(error)?;
                    Ok(())
                })
                .await?;
            }
        }
        self.grants_revision.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }
    pub async fn workspace_grants(
        &self,
        workspace_root: Option<PathBuf>,
    ) -> Result<Vec<WorkspaceGrant>> {
        let root = workspace_root.as_deref().map(utf8_path).transpose()?;
        let sqlite = match &self.backend {
            SessionBackend::Postgres(t) => return t.db.workspace_grants(root.as_deref()).await,
            SessionBackend::Sqlite(t) => &t.db,
        };
        sqlite
            .run_read(move |connection| {
                let mut grants = Vec::new();
                if let Some(root) = root {
                    let mut query = connection
                        .prepare("SELECT workspace_root, path, kind, mode FROM workspace_grants WHERE workspace_root=?1 ORDER BY workspace_root, path, kind")
                        .map_err(error)?;
                    let rows = query
                        .query_map([root], |row| {
                            Ok((
                                row.get::<_, String>(0)?,
                                row.get::<_, String>(1)?,
                                row.get::<_, String>(2)?,
                                row.get::<_, String>(3)?,
                            ))
                        })
                        .map_err(error)?;
                    for row in rows {
                        let (workspace_root, path, kind, mode) = row.map_err(error)?;
                        grants.push(WorkspaceGrant {
                            workspace_root: PathBuf::from(workspace_root),
                            path: PathBuf::from(path),
                            kind: if kind == "file" { GrantKind::File } else { GrantKind::Dir },
                            mode: if mode == "write" { GrantMode::Write } else { GrantMode::Read },
                        });
                    }
                } else {
                    let mut query = connection
                        .prepare("SELECT workspace_root, path, kind, mode FROM workspace_grants ORDER BY workspace_root, path, kind")
                        .map_err(error)?;
                    let rows = query
                        .query_map([], |row| {
                            Ok((
                                row.get::<_, String>(0)?,
                                row.get::<_, String>(1)?,
                                row.get::<_, String>(2)?,
                                row.get::<_, String>(3)?,
                            ))
                        })
                        .map_err(error)?;
                    for row in rows {
                        let (workspace_root, path, kind, mode) = row.map_err(error)?;
                        grants.push(WorkspaceGrant {
                            workspace_root: PathBuf::from(workspace_root),
                            path: PathBuf::from(path),
                            kind: if kind == "file" { GrantKind::File } else { GrantKind::Dir },
                            mode: if mode == "write" { GrantMode::Write } else { GrantMode::Read },
                        });
                    }
                }
                Ok(grants)
            })
            .await
    }
    pub async fn effective_grants(
        &self,
        session_id: &str,
        workspace_root: PathBuf,
    ) -> Result<Vec<SessionGrant>> {
        let session = self.grants(session_id).await?;
        let workspace = self.workspace_grants(Some(workspace_root)).await?;
        let mut merged: BTreeMap<(PathBuf, GrantKind), SessionGrant> = BTreeMap::new();
        for grant in session
            .into_iter()
            .chain(workspace.into_iter().map(|grant| grant.as_session_grant()))
        {
            merged
                .entry((grant.path.clone(), grant.kind))
                .and_modify(|existing| {
                    if grant.mode == GrantMode::Write {
                        existing.mode = GrantMode::Write;
                    }
                })
                .or_insert(grant);
        }
        Ok(merged.into_values().collect())
    }
    pub async fn set_session_tool_mode(
        &self,
        session_id: &str,
        mode: dim_agent_runtime::ToolMode,
    ) -> Result<()> {
        let session = session_id.to_owned();
        let sqlite = match &self.backend {
            SessionBackend::Postgres(t) => {
                return t
                    .db
                    .set_config_field(
                        &session,
                        "toolMode",
                        (!mode.is_normal()).then_some(mode.as_str()),
                    )
                    .await;
            }
            SessionBackend::Sqlite(t) => &t.db,
        };
        sqlite
            .run(move |connection| {
                let changed = if mode.is_normal() {
                    connection.execute(
                        "UPDATE agent_sessions SET config = json_remove(config, '$.toolMode') \
                         WHERE session_id = ?1",
                        params![&session],
                    )
                } else {
                    connection.execute(
                        "UPDATE agent_sessions SET config = json_set(config, '$.toolMode', ?2) \
                         WHERE session_id = ?1",
                        params![&session, mode.as_str()],
                    )
                }
                .map_err(error)?;
                if changed != 1 {
                    return Err(AgentError::Closed(session));
                }
                Ok(())
            })
            .await
    }
    pub async fn set_session_language(
        &self,
        session_id: &str,
        language: Option<ReplyLanguage>,
    ) -> Result<()> {
        let session = session_id.to_owned();
        let sqlite = match &self.backend {
            SessionBackend::Postgres(t) => {
                return t
                    .db
                    .set_config_field(
                        &session,
                        "language",
                        language.as_ref().map(|value| value.code()),
                    )
                    .await;
            }
            SessionBackend::Sqlite(t) => &t.db,
        };
        sqlite
            .run(move |connection| {
                let changed = match language {
                    Some(language) => connection.execute(
                        "UPDATE agent_sessions SET config = json_set(config, '$.language', ?2) \
                         WHERE session_id = ?1",
                        params![&session, language.code()],
                    ),
                    None => connection.execute(
                        "UPDATE agent_sessions SET config = json_remove(config, '$.language') \
                         WHERE session_id = ?1",
                        params![&session],
                    ),
                }
                .map_err(error)?;
                if changed != 1 {
                    return Err(AgentError::Closed(session));
                }
                Ok(())
            })
            .await
    }
    pub async fn set_session_environments(
        &self,
        session_id: &str,
        environments: Option<dim_agent_runtime::SessionEnvironmentsConfig>,
        on_demand_envs: Option<BTreeSet<String>>,
    ) -> Result<()> {
        let session = session_id.to_owned();
        let encoded = environments
            .as_ref()
            .map(serde_json::to_value)
            .transpose()
            .map_err(|err| AgentError::Storage(err.to_string()))?;
        let marks = if environments.is_some() {
            on_demand_envs
                .as_ref()
                .filter(|marks| !marks.is_empty())
                .map(serde_json::to_value)
                .transpose()
                .map_err(|err| AgentError::Storage(err.to_string()))?
        } else {
            None
        };
        let legacy = on_demand_envs.is_none();
        let sqlite = match &self.backend {
            SessionBackend::Postgres(t) => {
                return t
                    .db
                    .set_environment_record(
                        &session,
                        encoded.as_ref(),
                        marks.as_ref(),
                        legacy,
                        None,
                    )
                    .await;
            }
            SessionBackend::Sqlite(t) => &t.db,
        };
        sqlite
            .run(move |connection| {
                let encoded_str = encoded
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()
                    .map_err(|err| AgentError::Storage(err.to_string()))?;
                let marks_str = marks
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()
                    .map_err(|err| AgentError::Storage(err.to_string()))?;
                if legacy {
                    return rewrite_marks_immediate(
                        connection,
                        &session,
                        encoded_str.as_deref(),
                        None,
                    );
                }
                let changed = write_environment_record(
                    connection,
                    &session,
                    encoded_str.as_deref(),
                    marks_str.as_deref(),
                )
                .map_err(error)?;
                if changed != 1 {
                    return Err(AgentError::Closed(session.clone()));
                }
                Ok(())
            })
            .await
    }
    pub(crate) async fn mark_session_environment_on_demand(
        &self,
        session_id: &str,
        environments: &dim_agent_runtime::SessionEnvironmentsConfig,
        target: &str,
    ) -> Result<()> {
        let session = session_id.to_owned();
        let target = target.to_owned();
        let encoded = serde_json::to_value(environments)
            .map_err(|err| AgentError::Storage(err.to_string()))?;
        let sqlite = match &self.backend {
            SessionBackend::Postgres(t) => {
                return t
                    .db
                    .set_environment_record(
                        &session,
                        Some(&encoded),
                        None,
                        false,
                        Some(target.as_str()),
                    )
                    .await;
            }
            SessionBackend::Sqlite(t) => &t.db,
        };
        sqlite
            .run(move |connection| {
                let encoded_str = serde_json::to_string(&encoded)
                    .map_err(|err| AgentError::Storage(err.to_string()))?;
                rewrite_marks_immediate(
                    connection,
                    &session,
                    Some(&encoded_str),
                    Some(target.as_str()),
                )
            })
            .await
    }

    pub async fn grants(&self, session_id: &str) -> Result<Vec<SessionGrant>> {
        let id = session_id.to_owned();
        let sqlite = match &self.backend {
            SessionBackend::Postgres(t) => return t.db.grants(&id).await,
            SessionBackend::Sqlite(t) => &t.db,
        };
        sqlite.run_read(move |connection| {
                let mut query = connection
                    .prepare("SELECT path, kind, mode FROM session_grants WHERE session_id=?1 ORDER BY path, kind")
                    .map_err(error)?;
                let rows = query
                    .query_map([id], |row| {
                        let path: String = row.get(0)?;
                        let kind: String = row.get(1)?;
                        let mode: String = row.get(2)?;
                        Ok((path, kind, mode))
                    })
                    .map_err(error)?;
                let mut grants = Vec::new();
                for row in rows {
                    let (path, kind, mode) = row.map_err(error)?;
                    grants.push(SessionGrant {
                        path: PathBuf::from(path),
                        kind: if kind == "file" { GrantKind::File } else { GrantKind::Dir },
                        mode: if mode == "write" { GrantMode::Write } else { GrantMode::Read },
                    });
                }
                Ok(grants)
            })
            .await
    }
    pub async fn register(&self, session_id: &str, path: PathBuf) -> Result<()> {
        self.files
            .register(session_id.to_owned(), path)
            .await
            .map_err(error)
    }
    pub async fn owns(&self, session_id: &str, path: PathBuf) -> Result<bool> {
        self.files
            .owns(session_id.to_owned(), path)
            .await
            .map_err(error)
    }
    pub async fn owned_paths(&self, session_id: &str) -> Result<Vec<PathBuf>> {
        self.files
            .owned_paths(session_id.to_owned())
            .await
            .map_err(error)
    }
    pub async fn creation_record(
        &self,
        session_id: &str,
    ) -> Result<(SessionOrigin, Option<String>)> {
        #[cfg(feature = "testing")]
        if testing::take_creation_record_failure(session_id) {
            return Err(error("injected creation record read failure"));
        }
        let id = session_id.to_owned();
        let sqlite = match &self.backend {
            SessionBackend::Postgres(t) => return t.db.creation_record(&id).await,
            SessionBackend::Sqlite(t) => &t.db,
        };
        sqlite
            .run_read(move |connection| {
                let (text, parent): (String, Option<String>) = connection
                    .query_row(
                        "SELECT origin, leader_session_id FROM agent_sessions WHERE session_id=?1",
                        [&id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()
                    .map_err(error)?
                    .ok_or_else(|| AgentError::Closed(id))?;
                Ok((origin_from_stored(&text)?, parent))
            })
            .await
    }
    pub async fn owner(&self, id: &str) -> Result<Option<String>> {
        let id = id.to_owned();
        let sqlite = match &self.backend {
            SessionBackend::Postgres(t) => return t.db.owner(&id).await,
            SessionBackend::Sqlite(t) => &t.db,
        };
        sqlite
            .run_read(move |connection| {
                connection
                    .query_row(
                        "SELECT agent_id FROM session_owners WHERE session_id=?1",
                        [&id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(error)
            })
            .await
    }
    pub async fn has_records(&self, id: &str) -> Result<bool> {
        let id = id.to_owned();
        let sqlite = match &self.backend {
            SessionBackend::Postgres(t) => return t.db.has_records(&id).await,
            SessionBackend::Sqlite(t) => &t.db,
        };
        sqlite
            .run_read(move |connection| {
                connection
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM agent_sessions WHERE session_id=?1) \
                 OR EXISTS(SELECT 1 FROM session_owners WHERE session_id=?1) \
                 OR EXISTS(SELECT 1 FROM timeline_branches WHERE session_id=?1) \
                 OR EXISTS(SELECT 1 FROM timeline_events WHERE session_id=?1) \
                 OR EXISTS(SELECT 1 FROM timeline_content WHERE session_id=?1)",
                        [id],
                        |row| row.get(0),
                    )
                    .map_err(error)
            })
            .await
    }
    pub async fn delete_session(&self, id: &str) -> Result<bool> {
        dim_agent_runtime::check_session_id(id)?;
        let ownership = self.ownership.lock().await;
        let stored = self.has_records(id).await?;
        let blob_keys = if stored {
            self.files.remove_output(id).await?
        } else {
            Vec::new()
        };
        let sqlite = match &self.backend {
            SessionBackend::Postgres(timeline) => {
                timeline.release_session(id).await?;
                let removed = timeline.db.delete_owned_session(id).await?;
                self.files.delete_unowned_output_blobs(blob_keys).await;
                timeline.sweep_files.notify_one();
                return Ok(removed);
            }
            SessionBackend::Sqlite(timeline) => timeline,
        };
        Self::touch_worktree_directories(&sqlite.db, id, &ownership).await?;
        let session = id.to_owned();
        sqlite
            .db
            .run(move |connection| {
                connection
                    .execute(
                        "UPDATE session_launch_keys SET published=1 WHERE session_id=?1",
                        [session],
                    )
                    .map_err(error)?;
                Ok(())
            })
            .await?;
        sqlite.rollback_session(id).await?;
        self.files.delete_unowned_output_blobs(blob_keys).await;
        sqlite.sweep_files.notify_one();
        Ok(stored)
    }

    pub(in crate::storage) async fn touch_worktree_directories(
        db: &Arc<SqliteStorage>,
        session_id: &str,
        _ownership: &tokio::sync::MutexGuard<'_, OwnershipLock>,
    ) -> Result<()> {
        let session = session_id.to_owned();
        let now = sql_sequence(dim_agent_runtime::core::unix_millis())?;
        db.run(move |connection| {
            connection
                .execute(
                    "UPDATE worktree_directories SET last_used_at_ms=?1 \
                         WHERE (repository, root) IN \
                         (SELECT repository, root FROM session_worktrees WHERE session_id=?2)",
                    params![now, session],
                )
                .map_err(error)?;
            Ok(())
        })
        .await
    }
    pub async fn fork_session(
        &self,
        source: &str,
        fork: &str,
        at: u64,
        config: &str,
    ) -> Result<()> {
        self.copy_fork(source, fork, ForkPoint::Root(at), config, false)
            .await
    }
    pub(crate) async fn copy_fork(
        &self,
        source: &str,
        fork: &str,
        point: ForkPoint<'_>,
        config: &str,
        defer_owner: bool,
    ) -> Result<()> {
        dim_agent_runtime::check_session_id(source)?;
        dim_agent_runtime::check_session_id(fork)?;
        dim_agent_runtime::check_new_session_id(fork)?;
        let ownership = self.ownership.lock().await;
        if let Some(cwd) = config_cwd(config) {
            self.reject_deletion(&cwd, &ownership).await?;
        }
        match &self.backend {
            SessionBackend::Sqlite(t) => match point {
                ForkPoint::Root(at) => t.copy_root(source, fork, at, config, defer_owner).await,
                ForkPoint::Branch(segments, facts) => {
                    t.fork_branch_session(source, fork, segments, facts, config, defer_owner)
                        .await
                }
            },
            SessionBackend::Postgres(t) => {
                t.db.fork_session(source, fork, point, config, defer_owner)
                    .await
            }
        }
    }
    pub(crate) async fn publish_fork(&self, id: &str, agent: &str, version: u32) -> Result<()> {
        const SQL: &str =
            "INSERT INTO session_owners(session_id, agent_id, protocol_version) VALUES ($1,$2,$3)";
        match &self.backend {
            SessionBackend::Sqlite(t) => {
                let (id, agent) = (id.to_owned(), agent.to_owned());
                t.db.run(move |db| {
                    db.execute(SQL, params![id, agent, version])
                        .map_err(error)?;
                    Ok(())
                })
                .await
            }
            SessionBackend::Postgres(t) => {
                t.db.client()
                    .await?
                    .execute(SQL, &[&id, &agent, &(version as i32)])
                    .await
                    .map_err(crate::storage::postgres::db_error)?;
                Ok(())
            }
        }
    }
    pub async fn session_config_text(&self, session_id: &str) -> Result<Option<String>> {
        match &self.backend {
            SessionBackend::Sqlite(t) => t.session_config_text(session_id).await,
            SessionBackend::Postgres(t) => t.db.session_config_text(session_id).await,
        }
    }
    #[expect(
        clippy::too_many_arguments,
        reason = "one parameter per field the owned Session is created with"
    )]
    pub async fn create_owned_session(
        &self,
        session_id: &str,
        config: &SessionConfig,
        agent_id: &str,
        protocol_version: u32,
        leader: Option<String>,
        origin: SessionOrigin,
        worktree: Option<PreparedWorktree>,
    ) -> Result<()> {
        self.create_owned_session_with_launch(
            session_id,
            config,
            agent_id,
            protocol_version,
            leader.as_deref(),
            origin,
            worktree,
            None,
        )
        .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the owner signature mirrors the fields the Session is created with"
    )]
    pub(crate) async fn create_owned_session_with_launch(
        &self,
        session_id: &str,
        config: &SessionConfig,
        agent_id: &str,
        protocol_version: u32,
        leader: Option<&str>,
        origin: SessionOrigin,
        worktree: Option<PreparedWorktree>,
        launch: Option<LaunchKeyInput>,
    ) -> Result<()> {
        dim_agent_runtime::check_session_id(session_id)?;
        dim_agent_runtime::check_new_session_id(session_id)?;
        let session = session_id.to_owned();
        let config = config.clone();
        let agent = agent_id.to_owned();
        let leader = leader.map(str::to_owned);
        let ownership = self.ownership.lock().await;
        self.reject_deletion(Path::new(&config.cwd), &ownership)
            .await?;
        if !tokio::fs::metadata(&config.cwd)
            .await
            .map(|metadata| metadata.is_dir())
            .unwrap_or(false)
        {
            return Err(AgentError::InvalidInput(format!(
                "the Session workspace {} no longer exists",
                config.cwd
            )));
        }
        let worktree = worktree
            .map(
                |PreparedWorktree {
                     directory,
                     subtree,
                     source,
                 }|
                 -> Result<(String, String, String, String, i64)> {
                    let repository = stored_worktree_path(&directory.repository)?.to_owned();
                    let root = stored_worktree_path(&directory.root)?.to_owned();
                    if !subtree.starts_with(&directory.root) {
                        return Err(error(
                            "the inherited subtree must be inside the worktree root",
                        ));
                    }
                    let subtree = stored_worktree_path(&subtree)?.to_owned();
                    let source = stored_worktree_path(&source)?.to_owned();
                    let now = sql_sequence(dim_agent_runtime::core::unix_millis())?;
                    Ok((repository, root, subtree, source, now))
                },
            )
            .transpose()?;
        let sqlite = match &self.backend {
            SessionBackend::Postgres(t) => {
                return t
                    .db
                    .create_owned(
                        &session,
                        &config,
                        &agent,
                        protocol_version,
                        leader.as_deref(),
                        origin,
                        worktree.as_ref(),
                        launch.as_ref(),
                    )
                    .await;
            }
            SessionBackend::Sqlite(t) => &t.db,
        };
        write_with_output_root(sqlite, move |connection, output_root| {
            if create_session(
                connection,
                output_root,
                &session,
                &config,
                leader.as_deref(),
                origin,
            )? {
                return Ok(true);
            }
            connection
                .execute(
                    "INSERT INTO session_owners VALUES (?1, ?2, ?3)",
                    params![session, agent, protocol_version],
                )
                .map_err(error)?;
            if let Some((repository, root, subtree, source, now)) = &worktree {
                connection
                    .execute(
                        "INSERT INTO worktree_directories (repository, root, last_used_at_ms) \
                         VALUES (?1, ?2, ?3) ON CONFLICT (repository, root) \
                         DO UPDATE SET last_used_at_ms=excluded.last_used_at_ms",
                        params![repository, root, now],
                    )
                    .map_err(error)?;
                connection
                    .execute(
                        "INSERT INTO session_worktrees (session_id, repository, root, subtree, source_cwd) \
                         VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT (session_id, repository, root) \
                         DO UPDATE SET subtree=excluded.subtree, source_cwd=excluded.source_cwd",
                        params![session, repository, root, subtree, source],
                    )
                    .map_err(error)?;
            }
            if let Some(launch) = &launch {
                record_launch_key(
                    connection,
                    &launch.launch_id,
                    &launch.fingerprint,
                    &session,
                    &launch.policy,
                    launch.worktree.as_deref(),
                    launch.reserved_at_ms,
                    sql_sequence(dim_agent_runtime::core::unix_millis())?,
                )?;
            }
            Ok(false)
        })
        .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the imported Session fields commit in one atomic transaction"
    )]
    pub(crate) async fn import_session(
        &self,
        session_id: &str,
        config: &SessionConfig,
        agent_id: &str,
        protocol_version: u32,
        origin: SessionOrigin,
        title: Option<String>,
        records: Vec<StoredEvent>,
        launch: Option<LaunchKeyInput>,
    ) -> Result<()> {
        dim_agent_runtime::check_session_id(session_id)?;
        dim_agent_runtime::check_new_session_id(session_id)?;
        let session = session_id.to_owned();
        let config = config.clone();
        let agent = agent_id.to_owned();
        let ownership = self.ownership.lock().await;
        self.reject_deletion(Path::new(&config.cwd), &ownership)
            .await?;
        if !tokio::fs::metadata(&config.cwd)
            .await
            .map(|metadata| metadata.is_dir())
            .unwrap_or(false)
        {
            return Err(AgentError::InvalidInput(format!(
                "the Session workspace {} no longer exists",
                config.cwd
            )));
        }
        let sqlite = match &self.backend {
            SessionBackend::Postgres(t) => {
                return t
                    .db
                    .import_session(
                        &session,
                        &config,
                        &agent,
                        protocol_version,
                        origin,
                        title.as_deref(),
                        &records,
                        launch.as_ref(),
                    )
                    .await;
            }
            SessionBackend::Sqlite(t) => &t.db,
        };
        let prepared = prepare_import_events(&records)?;
        let batch = TimelineBatch {
            key: TimelineKey {
                session_id: session.clone(),
                branch_id: ROOT_BRANCH_ID.into(),
            },
            events: records,
            #[cfg(test)]
            fault: None,
        };
        write_with_output_root(sqlite, move |connection, output_root| {
            if create_session(connection, output_root, &session, &config, None, origin)? {
                return Ok(true);
            }
            connection
                .execute(
                    "INSERT INTO session_owners VALUES (?1, ?2, ?3)",
                    params![session, agent, protocol_version],
                )
                .map_err(error)?;
            if !batch.events.is_empty() {
                for row in &prepared.content {
                    codec::insert_content(
                        connection,
                        &session,
                        &row.hash,
                        row.kind,
                        &row.body,
                        true,
                    )?;
                }
                let mut outputs = BTreeMap::new();
                let mut non_output_branches = BTreeSet::new();
                write_batch(
                    connection,
                    &batch,
                    &prepared.lists,
                    ROOT_BRANCH_ID,
                    &mut outputs,
                    &mut non_output_branches,
                )?;
                for (branch, output) in &mut outputs {
                    flush_output(connection, &session, branch, output)?;
                }
            }
            crate::storage::catalog::refresh(connection, &session, ROOT_BRANCH_ID)?;
            crate::storage::text::initialize_session_text_index(connection, &session)?;
            if let Some(title) = &title {
                connection
                    .execute(
                        "INSERT INTO session_metadata (session_id, revision, title, title_source) VALUES (?1, 1, ?2, 'manual')",
                        params![session, title],
                    )
                    .map_err(error)?;
            }
            if let Some(launch) = &launch {
                record_launch_key(
                    connection,
                    &launch.launch_id,
                    &launch.fingerprint,
                    &session,
                    &launch.policy,
                    launch.worktree.as_deref(),
                    launch.reserved_at_ms,
                    sql_sequence(dim_agent_runtime::core::unix_millis())?,
                )?;
                connection
                    .execute(
                        "UPDATE session_launch_keys SET published = 1 WHERE launch_id = ?1 AND session_id = ?2",
                        params![launch.launch_id, session],
                    )
                    .map_err(error)?;
            }
            Ok(false)
        })
        .await
    }
    pub async fn associate_worktree(
        &self,
        session_id: &str,
        directory: WorktreeDirectory,
        subtree: PathBuf,
    ) -> Result<()> {
        let repository = stored_worktree_path(&directory.repository)?.to_owned();
        let root = stored_worktree_path(&directory.root)?.to_owned();
        let subtree_text = stored_worktree_path(&subtree)?.to_owned();
        if !subtree.starts_with(&directory.root) {
            return Err(error(
                "the inherited subtree must be inside the worktree root",
            ));
        }
        let ownership = self.ownership.lock().await;
        self.reject_deletion(&directory.root, &ownership).await?;
        if !tokio::fs::metadata(&directory.root)
            .await
            .map(|metadata| metadata.is_dir())
            .unwrap_or(false)
        {
            return Err(AgentError::InvalidInput(
                "the worktree root no longer exists".into(),
            ));
        }
        let session = session_id.to_owned();
        let now = sql_sequence(dim_agent_runtime::core::unix_millis())?;
        let sqlite = match &self.backend {
            SessionBackend::Postgres(t) => {
                return t
                    .db
                    .associate_worktree(&session, &repository, &root, &subtree_text, now)
                    .await;
            }
            SessionBackend::Sqlite(t) => &t.db,
        };
        sqlite
            .run(move |connection| {
                let tx = connection
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(error)?;
                let exists: bool = tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM agent_sessions WHERE session_id=?1)",
                        [&session],
                        |row| row.get(0),
                    )
                    .map_err(error)?;
                if !exists {
                    return Err(AgentError::Closed(session));
                }
                tx.execute(
                    "INSERT INTO worktree_directories (repository, root, last_used_at_ms) \
                     VALUES (?1, ?2, ?3) ON CONFLICT (repository, root) \
                     DO UPDATE SET last_used_at_ms=excluded.last_used_at_ms",
                    params![repository, root, now],
                )
                .map_err(error)?;
                tx.execute(
                    "INSERT INTO session_worktrees (session_id, repository, root, subtree) \
                     VALUES (?1, ?2, ?3, ?4) ON CONFLICT (session_id, repository, root) \
                     DO UPDATE SET subtree=excluded.subtree",
                    params![session, repository, root, subtree_text],
                )
                .map_err(error)?;
                tx.commit().map_err(error)
            })
            .await
    }

    pub async fn worktree_directories(&self) -> Result<Vec<WorktreeDirectoryRecord>> {
        let sqlite = match &self.backend {
            SessionBackend::Postgres(t) => return t.db.worktree_directories().await,
            SessionBackend::Sqlite(t) => &t.db,
        };
        sqlite.run_read(|connection| {
                connection
                    .prepare("SELECT repository, root, last_used_at_ms FROM worktree_directories ORDER BY repository, root")
                    .map_err(error)?
                    .query_map([], |row| {
                        Ok(WorktreeDirectoryRecord {
                            directory: WorktreeDirectory {
                                repository: PathBuf::from(row.get::<_, String>(0)?),
                                root: PathBuf::from(row.get::<_, String>(1)?),
                            },
                            last_used_at_ms: row.get(2)?,
                        })
                    })
                    .map_err(error)?
                    .collect::<rusqlite::Result<_>>()
                    .map_err(error)
            })
            .await
    }

    pub async fn sessions_under_workspace(&self, root: &Path) -> Result<Vec<String>> {
        let sqlite = match &self.backend {
            SessionBackend::Postgres(t) => return t.db.sessions_under_workspace(root).await,
            SessionBackend::Sqlite(t) => &t.db,
        };
        let root = root.to_path_buf();
        sqlite
            .run_read(move |connection| {
                let mut statement = connection
                    .prepare("SELECT session_id, cwd FROM session_catalog")
                    .map_err(error)?;
                let rows = statement
                    .query_map([], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })
                    .map_err(error)?;
                let mut sessions = Vec::new();
                for row in rows {
                    let (session, cwd) = row.map_err(error)?;
                    if Path::new(&cwd).starts_with(&root) {
                        sessions.push(session);
                    }
                }
                sessions.sort();
                Ok(sessions)
            })
            .await
    }

    pub async fn remove_worktree_directory(&self, directory: WorktreeDirectory) -> Result<bool> {
        let repository = stored_worktree_path(&directory.repository)?.to_owned();
        let root = stored_worktree_path(&directory.root)?.to_owned();
        let ownership = self.ownership.lock().await;
        self.reject_deletion(Path::new(&root), &ownership).await?;
        self.forget_worktree(repository, root).await
    }

    pub(in crate::storage) async fn forget_worktree(
        &self,
        repository: String,
        root: String,
    ) -> Result<bool> {
        let sqlite = match &self.backend {
            SessionBackend::Postgres(t) => {
                return t.db.remove_worktree_directory(&repository, &root).await;
            }
            SessionBackend::Sqlite(t) => &t.db,
        };
        sqlite
            .run(move |connection| {
                let tx = connection
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(error)?;
                let used: bool = tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM session_worktrees \
                         WHERE repository=?1 AND root=?2)",
                        params![repository, root],
                        |row| row.get(0),
                    )
                    .map_err(error)?;
                if used {
                    return Err(AgentError::InUse(
                        "the worktree directory still has Session associations".into(),
                    ));
                }
                let removed = tx
                    .execute(
                        "DELETE FROM worktree_directories WHERE repository=?1 AND root=?2",
                        params![repository, root],
                    )
                    .map_err(error)?;
                tx.commit().map_err(error)?;
                Ok(removed > 0)
            })
            .await
    }

    pub async fn remove_worktree(
        &self,
        directory: WorktreeDirectory,
        remove: impl FnOnce(PathBuf) -> BoxFuture<'static, Result<()>> + Send + 'static,
    ) -> Result<bool> {
        match self.remove_worktree_with(directory, remove).await {
            Ok(removed) => Ok(removed),
            Err(RemovalError::Store(error)) => Err(error),
            Err(RemovalError::Step(error)) => Err(error),
        }
    }

    pub(crate) async fn remove_worktree_with<E, F>(
        &self,
        directory: WorktreeDirectory,
        remove: F,
    ) -> std::result::Result<bool, RemovalError<E>>
    where
        E: Send + 'static,
        F: FnOnce(PathBuf) -> BoxFuture<'static, std::result::Result<(), E>> + Send + 'static,
    {
        let repository =
            stored_worktree_path(&directory.repository).map_err(RemovalError::Store)?;
        let root = stored_worktree_path(&directory.root).map_err(RemovalError::Store)?;
        let repository = repository.to_owned();
        let root = root.to_owned();
        let path = PathBuf::from(&root);
        let store = self.clone();
        tokio::spawn(async move {
            let deleting = {
                let ownership = store.ownership.lock().await;
                if !store
                    .worktree_usages(directory)
                    .await
                    .map_err(RemovalError::Store)?
                    .is_empty()
                {
                    return Err(RemovalError::Store(AgentError::InUse(
                        "the worktree directory still has Session associations".into(),
                    )));
                }
                let sessions = store
                    .sessions_under_workspace(&path)
                    .await
                    .map_err(RemovalError::Store)?;
                if let Some(session) = sessions.first() {
                    return Err(RemovalError::Store(AgentError::InUse(format!(
                        "Session {session} uses this worktree"
                    ))));
                }
                store
                    .begin_deletion(&path, &ownership)
                    .await
                    .map_err(RemovalError::Store)?
            };
            remove(path).await.map_err(RemovalError::Step)?;
            let _ownership = store.ownership.lock().await;
            let removed = store
                .forget_worktree(repository, root)
                .await
                .map_err(RemovalError::Store)?;
            drop(deleting);
            Ok(removed)
        })
        .await
        .map_err(|error| {
            RemovalError::Store(AgentError::Storage(format!(
                "the removal task failed: {error}"
            )))
        })?
    }

    pub async fn remove_unregistered_directory(
        &self,
        path: PathBuf,
        remove: impl FnOnce(PathBuf) -> BoxFuture<'static, Result<()>> + Send + 'static,
    ) -> Result<bool> {
        stored_worktree_path(&path)?;
        let store = self.clone();
        tokio::spawn(async move {
            let deleting = {
                let ownership = store.ownership.lock().await;
                match tokio::fs::symlink_metadata(&path).await {
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
                    Err(_) => {}
                }
                let directories = store.worktree_directories().await?;
                if let Some(record) = directories
                    .iter()
                    .find(|record| record.directory.root.starts_with(&path))
                {
                    return Err(AgentError::InUse(format!(
                        "{} is a recorded worktree directory; remove it by task id",
                        record.directory.root.display()
                    )));
                }
                let sessions = store.sessions_under_workspace(&path).await?;
                if let Some(session) = sessions.first() {
                    return Err(AgentError::InUse(format!(
                        "Session {session} uses {}",
                        path.display()
                    )));
                }
                store.begin_deletion(&path, &ownership).await?
            };
            remove(path).await?;
            drop(deleting);
            Ok(true)
        })
        .await
        .map_err(|error| AgentError::Storage(format!("the removal task failed: {error}")))?
    }

    pub(in crate::storage) async fn begin_deletion(
        &self,
        path: &Path,
        _ownership: &tokio::sync::MutexGuard<'_, OwnershipLock>,
    ) -> Result<Deleting> {
        let path = normalized(path).await;
        let mut deleting = self
            .deleting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(other) = deleting.iter().find(|other| overlaps(other, &path)) {
            return Err(AgentError::InUse(format!(
                "{} is being removed",
                other.display()
            )));
        }
        deleting.insert(path.clone());
        Ok(Deleting {
            store: self.clone(),
            path,
        })
    }

    pub(in crate::storage) async fn reject_deletion(
        &self,
        path: &Path,
        _ownership: &tokio::sync::MutexGuard<'_, OwnershipLock>,
    ) -> Result<()> {
        let path = normalized(path).await;
        let deleting = self
            .deleting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match deleting.iter().find(|other| overlaps(other, &path)) {
            Some(other) => Err(AgentError::InUse(format!(
                "{} is being removed",
                other.display()
            ))),
            None => Ok(()),
        }
    }

    pub async fn worktree_usages(
        &self,
        directory: WorktreeDirectory,
    ) -> Result<Vec<WorktreeUsage>> {
        let repository = stored_worktree_path(&directory.repository)?.to_owned();
        let root = stored_worktree_path(&directory.root)?.to_owned();
        let sqlite = match &self.backend {
            SessionBackend::Postgres(t) => return t.db.worktree_usages(&repository, &root).await,
            SessionBackend::Sqlite(t) => &t.db,
        };
        sqlite
            .run_read(move |connection| {
                connection
                    .prepare(
                        "SELECT session_id, subtree FROM session_worktrees \
                         WHERE repository=?1 AND root=?2 ORDER BY session_id",
                    )
                    .map_err(error)?
                    .query_map(params![repository, root], |row| {
                        Ok(WorktreeUsage {
                            session_id: row.get(0)?,
                            subtree: PathBuf::from(row.get::<_, String>(1)?),
                        })
                    })
                    .map_err(error)?
                    .collect::<rusqlite::Result<_>>()
                    .map_err(error)
            })
            .await
    }

    pub async fn worktree_origins(
        &self,
        sessions: &[String],
        cancelled: dim_agent_capabilities::host::CancelledFn,
    ) -> Result<Vec<WorktreeOrigin>> {
        if sessions.is_empty() {
            return Ok(Vec::new());
        }
        let token = tokio_util::sync::CancellationToken::new();
        let _cancel_on_drop = token.clone().drop_guard();
        let cancel = &token;
        dim_agent_capabilities::host::call_until_cancelled(cancelled, token.clone(), async move {
            let sqlite = match &self.backend {
                SessionBackend::Postgres(t) => {
                    return t.db.worktree_origins(sessions, cancel).await;
                }
                SessionBackend::Sqlite(t) => &t.db,
            };
            let sessions = serde_json::to_string(sessions).map_err(error)?;
            let cancel = cancel.clone();
            sqlite
                .run_read_cancellable(cancel, move |connection| {
                    connection
                    .prepare(
                        "SELECT session_id, repository, root, source_cwd FROM session_worktrees \
                         WHERE session_id IN (SELECT value FROM json_each(?1)) \
                         AND source_cwd IS NOT NULL \
                         ORDER BY session_id, repository, root",
                    )
                    .map_err(error)?
                    .query_map(params![sessions], |row| {
                        Ok(WorktreeOrigin {
                            session_id: row.get(0)?,
                            repository: PathBuf::from(row.get::<_, String>(1)?),
                            root: PathBuf::from(row.get::<_, String>(2)?),
                            source: PathBuf::from(row.get::<_, String>(3)?),
                        })
                    })
                    .map_err(error)?
                    .collect::<rusqlite::Result<_>>()
                    .map_err(error)
                })
                .await
        })
        .await
    }
}

pub(in crate::storage) fn stored_worktree_path(path: &Path) -> Result<&str> {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, Component::CurDir | Component::ParentDir))
    {
        return Err(error(
            "a worktree path must be absolute without relative components",
        ));
    }
    path.to_str()
        .ok_or_else(|| error("a worktree path must be UTF-8"))
}

pub(in crate::storage) async fn normalized(path: &Path) -> PathBuf {
    tokio::fs::canonicalize(path)
        .await
        .unwrap_or_else(|_| path.to_path_buf())
}

pub(in crate::storage) fn overlaps(one: &Path, other: &Path) -> bool {
    one.starts_with(other) || other.starts_with(one)
}

pub(in crate::storage) fn config_cwd(config: &str) -> Option<PathBuf> {
    let cwd = serde_json::from_str::<serde_json::Value>(config)
        .ok()?
        .get("cwd")?
        .as_str()?
        .to_owned();
    if cwd.is_empty() {
        return None;
    }
    Some(PathBuf::from(cwd))
}

pub struct SessionStorePlugin {
    pub(crate) postgres: Option<Arc<PostgresStorage>>,
    pub(crate) blob_store: Option<Arc<dyn crate::storage::BlobStore>>,
    pub(in crate::storage) files_root: usize,
    pub(in crate::storage) db: Key<SqliteStorage>,
}
impl SessionStorePlugin {
    pub fn new(names: &Names<'_>, files_root: usize) -> rutis::Result<Self> {
        Ok(Self {
            postgres: None,
            blob_store: None,
            files_root,
            db: names.key()?,
        })
    }

    pub fn with_blob_store(mut self, blob_store: Arc<dyn crate::storage::BlobStore>) -> Self {
        self.blob_store = Some(blob_store);
        self
    }
}
impl DynPlugin for SessionStorePlugin {
    fn name(&self) -> &str {
        "SessionStore"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.db.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let db = ctx.require_at(&self.db)?;
            let db_for_face = db.clone();
            let store = Arc::new(match &self.postgres {
                Some(pg) => {
                    pg.set_output_root(db.output_root.clone())?;
                    SessionStore::with_postgres(
                        db,
                        pg.clone(),
                        self.blob_store.clone(),
                        ctx.clone(),
                        self.files_root,
                    )
                }
                None => match &self.blob_store {
                    Some(blob) => SessionStore::with_blob_store(
                        db,
                        blob.clone(),
                        ctx.clone(),
                        self.files_root,
                    ),
                    None => SessionStore::new(db, ctx.clone(), self.files_root),
                },
            });
            let files = store.files.clone();
            let (backend, owned_files, titles) =
                (store.backend.clone(), files.clone(), store.titles.clone());
            ctx.effect(move || async move {
                titles.close().await;
                owned_files.close().await;
                match backend {
                    SessionBackend::Sqlite(timeline) => timeline.close().await,
                    SessionBackend::Postgres(timeline) => timeline.shutdown().await,
                }
                .map_err(Into::into)
            })?;
            files.start();
            ctx.provide_as::<SessionStore>(store.clone())?;
            ctx.provide_as::<crate::storage::StoreService>(Arc::new(
                crate::storage::StoreService::new(store.clone(), db_for_face),
            ))?;
            let associations = store.clone();
            ctx.provide_as::<WorktreeAssociations>(Arc::new(WorktreeAssociations::new(Arc::new(
                move |request: WorktreeAssociation| {
                    let store = associations.clone();
                    Box::pin(async move {
                        store
                            .associate_worktree(
                                &request.session_id,
                                request.directory(),
                                PathBuf::from(&request.subtree),
                            )
                            .await
                            .map_err(|error| WorktreeAssociationError::Failed {
                                message: error.to_string(),
                            })
                    })
                },
            ))))?;
            use dim_agent_capabilities::file_storage::plugin_records::PluginRecords;
            ctx.provide_as::<PluginRecords>(Arc::new(PluginRecords::new(
                store.backend.clone(),
                ctx.cancellation_token(),
            )))?;
            let binding = Arc::new(SessionFiles::new(Arc::new(files)));
            ctx.provide_as::<SessionFiles>(binding)?;
            Ok(Effect::Done)
        })
    }
}
