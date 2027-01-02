use super::{PostgresStorage, append_batch, db_error, insert_root, save_snapshot};
use crate::storage::{
    STORE_FORMAT, SqliteStorage, SqliteTimelineStore, backup::lock_database, binding,
    sqlite::error, timeline::read_sequence,
};
use dim_agent_runtime::{Result, TimelineKey, TimelineStore};
use dim_agent_types::RecoverySnapshot;
use rusqlite::{Connection, Row, types::ValueRef};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path, sync::Arc};
use tokio_postgres::{Transaction, types::ToSql};

type Parameters = Vec<Box<dyn ToSql + Send + Sync>>;
struct Table {
    name: &'static str,
    key: &'static str,
    columns: &'static [&'static str],
    values: fn(&Row<'_>) -> rusqlite::Result<Parameters>,
}

macro_rules! table {
    ($name:ident, $key:literal, $($field:ident : $ty:ty $(=> $convert:path)?),+) => {
        Table {
            name: stringify!($name), key: $key, columns: &[$(stringify!($field)),+],
            values: |row| Ok(vec![$(
                Box::new(row.get::<_, $ty>(stringify!($field))?$(.map($convert))?)
            ),+]),
        }
    };
}
const TABLES: &[Table] = &[
    table!(agent_sessions, "session_id",
        session_id: String, config: String, created_at_ms: i64,
        leader_session_id: Option<String>, origin: String, is_member: bool,
        archived_at_ms: Option<i64>),
    table!(agents, "agent_id",
        agent_id: String, profile: String, is_default: bool, owner_session_id: Option<String>),
    table!(session_owners, "session_id",
        session_id: String, agent_id: String, protocol_version: i32),
    table!(session_launch_keys, "launch_id",
        launch_id: String, fingerprint: String, session_id: Option<String>,
        policy: Option<String>, worktree: Option<String>, published: bool, created_at_ms: i64),
    table!(worktree_directories, "repository,root",
        repository: String, root: String, last_used_at_ms: Option<i64>),
    table!(session_worktrees, "session_id,repository,root",
        session_id: String, repository: String, root: String, subtree: String, source_cwd: Option<String>),
    table!(session_grants, "session_id,path,kind",
        session_id: String, path: String, kind: String, mode: String),
    table!(workspace_grants, "workspace_root,path,kind",
        workspace_root: String, path: String, kind: String, mode: String,
        created_at_ms: i64, last_used_ms: Option<i64>),
    table!(session_files, "file_id", file_id: String, node: Option<String>, writer: Option<String>),
    table!(session_file_owners, "session_id,file_id", session_id: String, file_id: String),
    table!(session_output_owners, "session_id,path", session_id: String, path: String),
    table!(session_metadata, "session_id",
        session_id: String, revision: i64, title: Option<String> => String::into_bytes,
        title_source: Option<String>),
];
const RECORDS: Table = table!(plugin_records, "store,key",
    store: String, key: String, revision: i64, body: String);

const CATALOG: Table = table!(session_catalog, "session_id",
    session_id: String, updated_at_ms: i64, preview: Option<String> => String::into_bytes, cwd: String);

fn sqlite_table_exists(connection: &Connection, table: &str) -> Result<bool> {
    connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
            [table],
            |row| row.get::<_, i64>(0),
        )
        .map(|exists| exists != 0)
        .map_err(error)
}

fn sqlite_column_exists(connection: &Connection, table: &str, column: &str) -> Result<bool> {
    let mut statement = connection
        .prepare(&format!("PRAGMA table_info(\"{table}\")"))
        .map_err(error)?;
    let mut rows = statement.query([]).map_err(error)?;
    while let Some(row) = rows.next().map_err(error)? {
        if row.get::<_, String>(1).map_err(error)? == column {
            return Ok(true);
        }
    }
    Ok(false)
}

fn has_scheduler(db: &mut Connection) -> Result<bool> {
    Ok(sqlite_table_exists(db, RECORDS.name)?
        && db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM plugin_records WHERE store='scheduler' AND key='')",
                [],
                |row| row.get::<_, bool>(0),
            )
            .map_err(error)?)
}

fn require_no_legacy_jobs(db: &mut Connection) -> Result<()> {
    if sqlite_table_exists(db, "settings_documents")?
        && db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM settings_documents WHERE source='user/schedule'
            AND (json_type(document)!='object' OR
            (json_type(document,'$.jobs') IS NOT NULL AND
             (json_type(document,'$.jobs')!='array' OR json_array_length(document,'$.jobs')>0))))",
                [],
                |row| row.get::<_, bool>(0),
            )
            .map_err(error)?
    {
        return Err(error(
            "Start this version of Dim once with the original home before importing scheduled jobs into PostgreSQL",
        ));
    }
    Ok(())
}

fn fingerprint(connection: &mut Connection) -> Result<String> {
    let mut hash = Sha256::new();
    let timelines = [
        ("timeline_branches", "session_id,branch_id"),
        ("timeline_content", "session_id,hash"),
        ("timeline_events", "session_id,branch_id,sequence"),
        (
            "timeline_snapshots",
            "session_id,branch_id,interpreter,sequence",
        ),
    ];
    let records = TABLES.iter().chain([&CATALOG]).map(|t| (t.name, t.key));
    let plugins = sqlite_table_exists(connection, RECORDS.name)?
        && connection
            .query_row("SELECT EXISTS(SELECT 1 FROM plugin_records)", [], |row| {
                row.get::<_, bool>(0)
            })
            .map_err(error)?;
    for (table, key) in records
        .chain(timelines)
        .chain(plugins.then_some((RECORDS.name, RECORDS.key)))
    {
        if table == "workspace_grants" && !sqlite_table_exists(connection, table)? {
            continue;
        }
        hash.update([0xfc]);
        hash.update(table.as_bytes());
        let mut query = connection
            .prepare(&format!("SELECT * FROM {table} ORDER BY {key}"))
            .map_err(error)?;
        let count = query.column_count();
        let mut rows = query.query([]).map_err(error)?;
        while let Some(row) = rows.next().map_err(error)? {
            hash.update([0xfd]);
            for i in 0..count {
                match row.get_ref(i).map_err(error)? {
                    ValueRef::Null => hash.update([0]),
                    ValueRef::Integer(integer) => {
                        hash.update([1]);
                        hash.update(integer.to_be_bytes());
                    }
                    ValueRef::Text(text) => {
                        hash.update([2]);
                        hash.update((text.len() as u64).to_be_bytes());
                        hash.update(text);
                    }
                    ValueRef::Blob(blob) => {
                        hash.update([3]);
                        hash.update((blob.len() as u64).to_be_bytes());
                        hash.update(blob);
                    }
                    _ => return Err(error("Unexpected SQLite field type in the Session import")),
                }
            }
        }
    }
    Ok(format!("{:x}", hash.finalize()))
}

async fn copy_table(
    db: &Arc<SqliteStorage>,
    tx: &Transaction<'_>,
    table: &'static Table,
) -> Result<()> {
    if table.name == "workspace_grants" {
        let exists = db
            .run_read(|connection| sqlite_table_exists(connection, "workspace_grants"))
            .await?;
        if !exists {
            return Ok(());
        }
    }
    let mut occupied = std::collections::HashSet::<String>::new();
    if table.name == RECORDS.name {
        if !db
            .run_read(|db| sqlite_table_exists(db, RECORDS.name))
            .await?
        {
            return Ok(());
        }
        tx.batch_execute("LOCK TABLE plugin_records IN SHARE ROW EXCLUSIVE MODE")
            .await
            .map_err(db_error)?;
        for row in tx
            .query("SELECT store FROM plugin_records WHERE key=''", &[])
            .await
            .map_err(db_error)?
        {
            occupied.insert(row.get(0));
        }
    }
    let columns = table.columns.join(",");
    let derived = if table.name == "agent_sessions" {
        let has_archived_at = db
            .run_read(|connection| {
                sqlite_column_exists(connection, "agent_sessions", "archived_at_ms")
            })
            .await?;
        if has_archived_at {
            ", coalesce(CASE WHEN json_valid(config) THEN json_extract(config,'$.collaborationRole')='member' END,0) AS is_member"
        } else {
            ", coalesce(CASE WHEN json_valid(config) THEN json_extract(config,'$.collaborationRole')='member' END,0) AS is_member, NULL AS archived_at_ms"
        }
    } else {
        ""
    };
    let source_sql = format!(
        "SELECT rowid,*{derived} FROM {} WHERE rowid>=?1 ORDER BY rowid LIMIT 128",
        table.name
    );
    let parameters = (1..=table.columns.len())
        .map(|i| format!("${i}"))
        .collect::<Vec<_>>()
        .join(",");
    let insert = tx
        .prepare(&format!(
            "INSERT INTO {}({columns}) VALUES({parameters})",
            table.name
        ))
        .await
        .map_err(db_error)?;
    let mut next = Some(i64::MIN);
    while let Some(first) = next {
        let sql = source_sql.clone();
        let skip = occupied.clone();
        let page = db
            .run_read(move |connection| {
                connection
                    .prepare(&sql)
                    .and_then(|mut statement| {
                        statement
                            .query_map([first], |row| {
                                let fields = if !skip.is_empty()
                                    && skip.contains(&row.get::<_, String>("store")?)
                                {
                                    Vec::new()
                                } else {
                                    (table.values)(row)?
                                };
                                Ok((row.get::<_, i64>(0)?, fields))
                            })?
                            .collect::<rusqlite::Result<Vec<_>>>()
                    })
                    .map_err(error)
            })
            .await?;
        next = page.last().and_then(|(id, _)| id.checked_add(1));
        for (_, fields) in &page {
            if fields.is_empty() {
                continue;
            }
            let args: Vec<&(dyn ToSql + Sync)> =
                fields.iter().map(|f| &**f as &(dyn ToSql + Sync)).collect();
            tx.execute(&insert, &args).await.map_err(db_error)?;
        }
    }
    Ok(())
}

async fn copy_timeline(
    db: &Arc<SqliteStorage>,
    timeline: &SqliteTimelineStore,
    tx: &Transaction<'_>,
    session: &str,
) -> Result<()> {
    insert_root(tx, session).await?;
    let branches = timeline.branches(session).await?;
    let count = branches.len();
    let mut by_parent = BTreeMap::new();
    for branch in branches {
        by_parent
            .entry(branch.info.parent.clone())
            .or_insert_with(Vec::new)
            .push(branch);
    }
    let mut pending = by_parent.remove(&None).unwrap_or_default();
    while let Some(branch) = pending.pop() {
        let key = TimelineKey {
            session_id: session.into(),
            branch_id: branch.info.id.clone(),
        };
        let mut after = 0;
        while after < branch.sequence {
            let records = timeline
                .read_stored_page(&key, after, 128, branch.sequence)
                .await?;
            after = records
                .last()
                .ok_or_else(|| error("SQLite history ends before its recorded head"))?
                .event
                .sequence;
            append_batch(tx, &key, &records).await?;
        }
        let target = tx
            .query_one(
                "SELECT parent,branch_point,create_anchor,sequence,title FROM timeline_branches
             WHERE session_id=$1 AND branch_id=$2",
                &[&session, &key.branch_id],
            )
            .await
            .map_err(db_error)?;
        if target.get::<_, Option<String>>(0) != branch.info.parent
            || target.get::<_, Option<i64>>(1).map(|n| n as u64) != branch.info.branch_point
            || target.get::<_, Option<i64>>(2).map(|n| n as u64) != branch.info.create_anchor
            || target.get::<_, i64>(3) as u64 != branch.sequence
        {
            return Err(error(
                "Imported branch directory disagrees with the source history",
            ));
        }
        let title: Option<String> = target
            .get::<_, Option<&[u8]>>(4)
            .map(|bytes| {
                std::str::from_utf8(bytes)
                    .map(str::to_owned)
                    .map_err(|_| error("PostgreSQL branch title is not valid UTF-8"))
            })
            .transpose()?;
        if title.is_some() != branch.info.parent.is_some()
            || branch
                .info
                .title
                .as_deref()
                .is_some_and(|expected| title.as_deref() != Some(expected))
        {
            return Err(error(
                "Imported branch title disagrees with the source history",
            ));
        }
        let snapshot_key = key.clone();
        let anchors = db
            .run_read(move |connection| {
                let mut query = connection
                    .prepare(
                        "SELECT sequence,interpreter FROM timeline_snapshots
                 WHERE session_id=?1 AND branch_id=?2 ORDER BY interpreter,sequence",
                    )
                    .map_err(error)?;
                query
                    .query_map([&snapshot_key.session_id, &snapshot_key.branch_id], |row| {
                        Ok((read_sequence(row, 0)?, row.get::<_, String>(1)?))
                    })
                    .map_err(error)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(error)
            })
            .await?;
        for (sequence, interpreter) in anchors {
            let snapshot: RecoverySnapshot = timeline
                .latest_snapshot(&key, sequence, &interpreter)
                .await?
                .filter(|s| s.sequence == sequence)
                .ok_or_else(|| error("SQLite snapshot is missing its anchor"))?;
            save_snapshot(tx, &key, &snapshot).await?;
        }
        if let Some(children) = by_parent.remove(&Some(key.branch_id)) {
            pending.extend(children);
        }
    }
    let imported_count: i64 = tx
        .query_one(
            "SELECT count(*) FROM timeline_branches WHERE session_id=$1",
            &[&session],
        )
        .await
        .map_err(db_error)?
        .get(0);
    if imported_count as usize != count || !by_parent.is_empty() {
        return Err(error("Imported branch directory size differs from SQLite"));
    }
    Ok(())
}

async fn transfer(
    db: &Arc<SqliteStorage>,
    pg: &PostgresStorage,
    path: &Path,
    check_legacy: bool,
) -> Result<i64> {
    let mut client = pg.client().await?;
    let mut tx = client.transaction().await.map_err(db_error)?;
    let mut version = pg.checked_format(&tx).await?;
    let empty = version.is_none();
    if empty {
        if check_legacy {
            db.run_read(require_no_legacy_jobs).await?;
        }
        pg.admit_format(&tx, version).await?;
        tx.commit().await.map_err(db_error)?;
        pg.initialized.get_or_init(|| ());
        tx = client.transaction().await.map_err(db_error)?;
        version = pg.checked_format(&tx).await?;
    }
    tx.batch_execute("LOCK TABLE agent_sessions, agents, worktree_directories, session_files, session_launch_keys IN ACCESS EXCLUSIVE MODE").await.map_err(db_error)?;
    let previous = tx
        .query_opt(
            "SELECT source_path,fingerprint,session_count FROM sqlite_import WHERE singleton",
            &[],
        )
        .await
        .map_err(db_error)?;
    let source = path.as_os_str().as_encoded_bytes();
    if let Some(previous) = previous {
        let digest = db.run_read(fingerprint).await?;
        if previous.get::<_, &[u8]>(0) != source || previous.get::<_, &str>(1) != digest {
            return Err(error(
                "PostgreSQL already imported a different SQLite snapshot",
            ));
        }
        pg.admit_format(&tx, version).await?;
        binding::begin_import(path, pg.store_id())?;
        tx.commit().await.map_err(db_error)?;
        return Ok(previous.get(2));
    }
    if check_legacy && !empty {
        db.run_read(require_no_legacy_jobs).await?;
    }
    let occupied: bool = tx
        .query_one(
            "SELECT EXISTS(SELECT 1 FROM agent_sessions) OR EXISTS(SELECT 1 FROM agents)
             OR EXISTS(SELECT 1 FROM worktree_directories) OR EXISTS(SELECT 1 FROM session_files)
             OR EXISTS(SELECT 1 FROM session_launch_keys)",
            &[],
        )
        .await
        .map_err(db_error)?
        .get(0);
    if occupied {
        return Err(error(
            "PostgreSQL already contains Session data; import requires an empty store",
        ));
    }
    binding::clear_pending_import(path)?;
    let digest = db.run_read(fingerprint).await?;
    pg.admit_format(&tx, version).await?;
    for table in TABLES.iter().chain([&RECORDS]) {
        copy_table(db, &tx, table).await?;
    }
    let sessions = db
        .run_read(|connection| {
            connection
                .prepare("SELECT session_id FROM agent_sessions ORDER BY session_id")
                .and_then(|mut q| {
                    q.query_map([], |r| r.get::<_, String>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()
                })
                .map_err(error)
        })
        .await?;
    let timeline = SqliteTimelineStore::new(db.clone());
    let histories = async {
        for session in &sessions {
            copy_timeline(db, &timeline, &tx, session).await?;
        }
        Ok(())
    }
    .await;
    histories.and(timeline.close().await)?;
    copy_table(db, &tx, &CATALOG).await?;
    super::catalog::import_models(&tx).await?;
    let count = sessions.len() as i64;
    tx.execute("INSERT INTO sqlite_import(singleton,source_path,fingerprint,session_count) VALUES(TRUE,$1,$2,$3)", &[&source, &digest, &count]).await.map_err(db_error)?;
    binding::begin_import(path, pg.store_id())?;
    tx.commit().await.map_err(db_error)?;
    Ok(count)
}

pub(crate) async fn import_postgres(database: &Path, pg: &PostgresStorage) -> Result<i64> {
    let path = database.canonicalize().map_err(error)?;
    let _lease = lock_database(&path)?;
    let count = import_locked(&path, pg).await?;
    binding::claim(&path, pg.store_id())?;
    Ok(count)
}

pub(in crate::storage) async fn import_locked(path: &Path, pg: &PostgresStorage) -> Result<i64> {
    let resuming = binding::check_import(path, pg.store_id())?;
    let (db, format) = SqliteStorage::open_read_only(path.to_path_buf())?;
    if !(57..=STORE_FORMAT).contains(&format) {
        return Err(error(format!(
            "SQLite format v{format} must be at v57 through v{STORE_FORMAT} before import"
        )));
    }
    let result = async {
        let migrated = db.run_read(has_scheduler).await?;
        let count = transfer(&db, pg, path, !resuming && !migrated).await?;
        if !migrated {
            eprintln!(
                "To bring over scheduled jobs and loops, start Dim once with the original home before changing hosts."
            );
        }
        Ok(count)
    }
    .await;
    db.close().await?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::SqliteStorage;

    fn pre_v66_fingerprint(connection: &mut Connection) -> String {
        let mut hash = Sha256::new();
        let timelines = [
            ("timeline_branches", "session_id,branch_id"),
            ("timeline_content", "session_id,hash"),
            ("timeline_events", "session_id,branch_id,sequence"),
            (
                "timeline_snapshots",
                "session_id,branch_id,interpreter,sequence",
            ),
        ];
        let records = TABLES
            .iter()
            .filter(|t| t.name != "workspace_grants")
            .chain([&CATALOG])
            .map(|t| {
                let key = if t.name == "session_grants" {
                    "session_id,path"
                } else {
                    t.key
                };
                (t.name, key)
            });
        for (table, key) in records.chain(timelines) {
            hash.update([0xfc]);
            hash.update(table.as_bytes());
            let mut query = connection
                .prepare(&format!("SELECT * FROM {table} ORDER BY {key}"))
                .unwrap();
            let count = query.column_count();
            let mut rows = query.query([]).unwrap();
            while let Some(row) = rows.next().unwrap() {
                hash.update([0xfd]);
                for i in 0..count {
                    match row.get_ref(i).unwrap() {
                        ValueRef::Null => hash.update([0]),
                        ValueRef::Integer(integer) => {
                            hash.update([1]);
                            hash.update(integer.to_be_bytes());
                        }
                        ValueRef::Text(text) => {
                            hash.update([2]);
                            hash.update((text.len() as u64).to_be_bytes());
                            hash.update(text);
                        }
                        ValueRef::Blob(blob) => {
                            hash.update([3]);
                            hash.update((blob.len() as u64).to_be_bytes());
                            hash.update(blob);
                        }
                        _ => panic!("unexpected sqlite field type"),
                    }
                }
            }
        }
        format!("{:x}", hash.finalize())
    }

    #[tokio::test]
    async fn pre_v66_fingerprint_matches_previous_release_for_resumable_imports() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("pre-v66.sqlite");
        let db = SqliteStorage::open(db_path.clone()).unwrap();
        db.close().await.unwrap();

        let mut conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "INSERT INTO agent_sessions(session_id, config, created_at_ms, origin)
             VALUES ('s1', '{}', 1, 'client');
             INSERT INTO session_grants(session_id, path, kind, mode)
             VALUES ('s1', '/tmp/a', 'dir', 'read');
             PRAGMA foreign_keys=OFF;
             DROP TABLE plugin_records;
             DROP TABLE workspace_grants;
             PRAGMA legacy_alter_table=ON;
             ALTER TABLE session_grants RENAME TO session_grants_v66;
             CREATE TABLE session_grants (session_id TEXT NOT NULL REFERENCES agent_sessions(session_id), path TEXT NOT NULL, kind TEXT NOT NULL CHECK (kind IN ('file', 'dir')), mode TEXT NOT NULL CHECK (mode IN ('read', 'write')), PRIMARY KEY (session_id, path));
             INSERT INTO session_grants SELECT session_id, path, kind, mode FROM session_grants_v66;
             DROP TABLE session_grants_v66;
             DROP INDEX IF EXISTS agent_sessions_by_leader;
             ALTER TABLE agent_sessions RENAME TO agent_sessions_v68;
             CREATE TABLE agent_sessions (session_id TEXT NOT NULL PRIMARY KEY, config TEXT NOT NULL, created_at_ms INTEGER NOT NULL CHECK(created_at_ms >= 0), leader_session_id TEXT REFERENCES agent_sessions(session_id), origin TEXT NOT NULL DEFAULT 'unknown' CHECK (origin IN ('client', 'acp', 'internal', 'unknown', 'automation')));
             INSERT INTO agent_sessions SELECT session_id, config, created_at_ms, leader_session_id, origin FROM agent_sessions_v68;
             DROP TABLE agent_sessions_v68;
             CREATE INDEX agent_sessions_by_leader ON agent_sessions(leader_session_id);
             PRAGMA legacy_alter_table=OFF;
             DROP TABLE agent_store_format;
             CREATE TABLE agent_store_format (version INTEGER NOT NULL PRIMARY KEY CHECK (version = 65));
             INSERT INTO agent_store_format VALUES (65);
             PRAGMA foreign_keys=ON;",
        )
        .unwrap();
        let expected_v65 = pre_v66_fingerprint(&mut conn);
        let actual_v65 = fingerprint(&mut conn).unwrap();
        assert_eq!(
            actual_v65, expected_v65,
            "pre-v66 sources without workspace_grants must keep the exact previous-release fingerprint"
        );

        conn.execute_batch(
            "CREATE TABLE workspace_grants (workspace_root TEXT NOT NULL, path TEXT NOT NULL, kind TEXT NOT NULL CHECK (kind IN ('file', 'dir')), mode TEXT NOT NULL CHECK (mode IN ('read', 'write')), created_at_ms INTEGER NOT NULL, last_used_ms INTEGER, PRIMARY KEY (workspace_root, path, kind));",
        )
        .unwrap();
        let with_empty_table = fingerprint(&mut conn).unwrap();
        assert_ne!(with_empty_table, actual_v65);
        conn.execute(
            "INSERT INTO workspace_grants(workspace_root, path, kind, mode, created_at_ms) VALUES ('/work', '/extra', 'dir', 'write', 42)",
            [],
        )
        .unwrap();
        let with_grant_row = fingerprint(&mut conn).unwrap();
        assert_ne!(with_grant_row, with_empty_table);
    }
}
