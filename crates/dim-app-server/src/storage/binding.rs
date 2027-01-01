use super::sqlite::storage;
use dim_agent_runtime::Result;
use rusqlite::Connection;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use uuid::Uuid;

fn marker(database: &Path) -> PathBuf {
    let mut path = database.as_os_str().to_owned();
    path.push(".session-store");
    path.into()
}

enum Binding {
    Pending(Uuid),
    Bound(Uuid),
}

fn read_binding(database: &Path) -> Result<Option<Binding>> {
    let bytes = match fs::read(marker(database)) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(storage(err)),
    };
    let binding = match bytes.as_slice() {
        [b'P', id @ ..] if id.len() == 16 => Uuid::from_slice(id).map(Binding::Pending),
        id => Uuid::from_slice(id).map(Binding::Bound),
    };
    binding
        .map(Some)
        .map_err(|_| storage("Invalid local Session store binding"))
}

fn pending_import() -> dim_agent_runtime::AgentError {
    storage(
        "This local store has a pending PostgreSQL Session import. Run app-server --import-postgres with the original PostgreSQL target before starting the daemon.",
    )
}

fn different_store() -> dim_agent_runtime::AgentError {
    storage(
        "This local store belongs to a PostgreSQL Session database. Its authoritative Session records are in the originally bound PostgreSQL database.",
    )
}

pub(super) fn check_import(database: &Path, id: &str) -> Result<bool> {
    let expected = Uuid::parse_str(id).map_err(storage)?;
    match read_binding(database)? {
        None => Ok(false),
        Some(Binding::Bound(stored) | Binding::Pending(stored)) if stored == expected => Ok(true),
        Some(Binding::Pending(_)) => Err(pending_import()),
        Some(Binding::Bound(_)) => Err(different_store()),
    }
}

pub(super) fn needs_binding(database: &Path, id: Option<&str>) -> Result<bool> {
    let expected = id.map(Uuid::parse_str).transpose().map_err(storage)?;
    match (read_binding(database)?, expected) {
        (Some(Binding::Pending(_)), _) => Err(pending_import()),
        (Some(Binding::Bound(stored)), Some(requested)) if stored == requested => Ok(false),
        (Some(Binding::Bound(_)), _) => Err(different_store()),
        (None, requested) => Ok(requested.is_some()),
    }
}

pub(super) fn require_empty_sessions(db: &Connection) -> Result<()> {
    let occupied: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_sessions) OR EXISTS(SELECT 1 FROM agents)
                 OR EXISTS(SELECT 1 FROM session_launch_keys) OR EXISTS(SELECT 1 FROM session_files)
                 OR EXISTS(SELECT 1 FROM worktree_directories)
                 OR EXISTS(SELECT 1 FROM plugin_records WHERE key='')",
            [],
            |row| row.get(0),
        )
        .map_err(storage)?;
    if occupied {
        return Err(storage(
            "The local SQLite store contains Session records. Stop the daemon and run app-server --import-postgres before starting PostgreSQL Session storage.",
        ));
    }
    Ok(())
}

pub(super) fn begin_import(database: &Path, id: &str) -> Result<()> {
    if read_binding(database)?.is_none() {
        let id = Uuid::parse_str(id).map_err(storage)?;
        let mut bytes = [b'P'; 17];
        bytes[1..].copy_from_slice(id.as_bytes());
        write_binding(database, &bytes, false)?;
    }
    Ok(())
}

pub(super) fn clear_pending_import(database: &Path) -> Result<()> {
    if matches!(read_binding(database)?, Some(Binding::Pending(_))) {
        fs::remove_file(marker(database)).map_err(storage)?;
        sync_directory(database)?;
    }
    Ok(())
}

pub(super) fn claim(database: &Path, id: &str) -> Result<()> {
    let id = Uuid::parse_str(id).map_err(storage)?;
    match read_binding(database)? {
        Some(Binding::Bound(stored)) if stored == id => Ok(()),
        Some(Binding::Pending(stored)) if stored == id => {
            write_binding(database, id.as_bytes(), true)
        }
        Some(_) => Err(different_store()),
        None => write_binding(database, id.as_bytes(), false),
    }
}

fn write_binding(database: &Path, bytes: &[u8], replace_pending: bool) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(directory(database)?).map_err(storage)?;
    file.write_all(bytes).map_err(storage)?;
    file.as_file().sync_all().map_err(storage)?;
    if replace_pending {
        file.persist(marker(database))
    } else {
        file.persist_noclobber(marker(database))
    }
    .map_err(|err| storage(err.error))?;
    sync_directory(database)
}

fn directory(database: &Path) -> Result<&Path> {
    database
        .parent()
        .ok_or_else(|| storage("Missing database directory"))
}

fn sync_directory(_database: &Path) -> Result<()> {
    #[cfg(unix)]
    fs::File::open(directory(_database)?)
        .and_then(|dir| dir.sync_all())
        .map_err(storage)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{SqliteStorage, backup_store, export_timeline, vacuum_store};

    #[tokio::test]
    async fn local_session_files_cannot_change_backend_on_reopen() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("dimcode.sqlite");
        let id = Uuid::new_v4().to_string();
        let open = |id: &str| SqliteStorage::open_reporting(path.clone(), None, None, Some(id));
        open(&id).unwrap().close().await.unwrap();
        assert!(SqliteStorage::open(path.clone()).is_err());
        assert!(open(&Uuid::new_v4().to_string()).is_err());
        assert!(backup_store(path.clone(), home.path().join("stale-backup")).is_err());
        assert!(vacuum_store(path.clone()).is_err());
        let mut exported = Vec::new();
        let err = export_timeline(path.clone(), "old-session", &mut exported)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("PostgreSQL"));
        assert!(exported.is_empty());
        open(&id).unwrap().close().await.unwrap();
    }

    #[tokio::test]
    async fn an_imported_scheduler_requires_transfer_even_after_all_jobs_are_deleted() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("dimcode.sqlite");
        SqliteStorage::open(path.clone())
            .unwrap()
            .close()
            .await
            .unwrap();
        Connection::open(&path)
            .unwrap()
            .execute(
                "INSERT INTO plugin_records VALUES ('scheduler','',4,'')",
                [],
            )
            .unwrap();
        let id = Uuid::new_v4().to_string();
        let error = SqliteStorage::open_reporting(path, None, None, Some(&id))
            .err()
            .unwrap();
        assert!(error.to_string().contains("--import-postgres"));
    }

    #[tokio::test]
    async fn switching_a_populated_sqlite_store_requires_import() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("dimcode.sqlite");
        SqliteStorage::open(path.clone())
            .unwrap()
            .close()
            .await
            .unwrap();
        Connection::open(&path).unwrap().execute(
            "INSERT INTO agent_sessions(session_id,config,created_at_ms) VALUES ('original','{}',1)",
            [],
        ).unwrap();
        let id = Uuid::new_v4().to_string();
        let error = SqliteStorage::open_reporting(path.clone(), None, None, Some(&id))
            .err()
            .unwrap();
        assert!(error.to_string().contains("--import-postgres"));
        {
            let _lease = crate::storage::backup::lock_database(&path).unwrap();
            begin_import(&path, &id).unwrap();
            check_import(&path, &id).unwrap();
            assert!(check_import(&path, &Uuid::new_v4().to_string()).is_err());
        }
        for backend in [None, Some(id.as_str())] {
            let error = SqliteStorage::open_reporting(path.clone(), None, None, backend)
                .err()
                .unwrap();
            assert!(
                error
                    .to_string()
                    .contains("pending PostgreSQL Session import")
            );
        }
        {
            let _lease = crate::storage::backup::lock_database(&path).unwrap();
            clear_pending_import(&path).unwrap();
        }
        SqliteStorage::open(path.clone())
            .unwrap()
            .close()
            .await
            .unwrap();
        let count: i64 = Connection::open(path)
            .unwrap()
            .query_row("SELECT count(*) FROM agent_sessions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
    }
}
