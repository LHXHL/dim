use super::*;
use dim_app_server::storage::{
    PreparedWorktree, SessionStore, WorktreeDirectory, WorktreeOrigin, WorktreeUsage,
};

#[tokio::test]
async fn worktree_usage_survives_reopen_but_is_not_copied_by_fork_or_owned_by_sessions() {
    let database = Database::new();
    let directory = database.0.parent().unwrap().canonicalize().unwrap();
    let worktree = WorktreeDirectory {
        repository: directory.join("repo/.git"),
        root: directory.join("repo-wt"),
    };
    std::fs::create_dir_all(worktree.root.join("packages/a")).unwrap();
    std::fs::create_dir_all(worktree.root.join("packages/b")).unwrap();
    let source_file = worktree.root.join("untracked.txt");
    std::fs::write(&source_file, "user content").unwrap();
    let root = rutis::Ctx::root().unwrap();
    (&root.plugin(FileStoragePlugin::new(vec![directory])))
        .await
        .unwrap();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let sessions = SessionStore::new(db.clone(), root.clone(), 0);
    let store = SqliteTimelineStore::new(db.clone());
    for session in ["source", "other"] {
        store
            .create_session(session, &SessionConfig::default())
            .await
            .unwrap();
    }
    for _ in 0..2 {
        sessions
            .associate_worktree("source", worktree.clone(), worktree.root.clone())
            .await
            .unwrap();
    }
    sessions
        .associate_worktree("source", worktree.clone(), worktree.root.join("packages/a"))
        .await
        .unwrap();
    sessions
        .associate_worktree("other", worktree.clone(), worktree.root.join("packages/b"))
        .await
        .unwrap();
    let config = sessions
        .session_config_text("source")
        .await
        .unwrap()
        .unwrap();
    sessions
        .fork_session("source", "fork", 0, &config)
        .await
        .unwrap();
    let expected = vec![
        WorktreeUsage {
            session_id: "other".into(),
            subtree: worktree.root.join("packages/b"),
        },
        WorktreeUsage {
            session_id: "source".into(),
            subtree: worktree.root.join("packages/a"),
        },
    ];
    let directories: Vec<_> = sessions
        .worktree_directories()
        .await
        .unwrap()
        .into_iter()
        .map(|record| record.directory)
        .collect();
    assert_eq!(directories, std::slice::from_ref(&worktree));
    assert_eq!(
        sessions.worktree_usages(worktree.clone()).await.unwrap(),
        expected
    );
    drop(sessions);
    store.close().await.unwrap();
    db.close().await.unwrap();

    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let sessions = SessionStore::new(db.clone(), root.clone(), 0);
    let store = SqliteTimelineStore::new(db.clone());
    assert_eq!(
        sessions.worktree_usages(worktree.clone()).await.unwrap(),
        expected
    );
    assert!(sessions.delete_session("source").await.unwrap());
    assert_eq!(
        sessions.worktree_usages(worktree.clone()).await.unwrap(),
        expected[..1]
    );
    assert!(sessions.delete_session("other").await.unwrap());
    assert!(sessions.delete_session("fork").await.unwrap());
    assert!(
        sessions
            .worktree_usages(worktree.clone())
            .await
            .unwrap()
            .is_empty()
    );
    let directories: Vec<_> = sessions
        .worktree_directories()
        .await
        .unwrap()
        .into_iter()
        .map(|record| record.directory)
        .collect();
    assert_eq!(directories, [worktree]);
    assert_eq!(
        std::fs::read_to_string(source_file).unwrap(),
        "user content"
    );
    drop(sessions);
    store.close().await.unwrap();
    db.close().await.unwrap();
    root.shutdown().await.unwrap();
}

#[tokio::test]
async fn failed_worktree_association_changes_neither_directory_nor_usage() {
    let database = Database::new();
    let directory = database.0.parent().unwrap().canonicalize().unwrap();
    let worktree = WorktreeDirectory {
        repository: directory.join("repo/.git"),
        root: directory.join("repo-wt"),
    };
    std::fs::create_dir_all(&worktree.root).unwrap();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let sessions = SessionStore::new(db.clone(), rutis::Ctx::root().unwrap(), 0);
    let store = SqliteTimelineStore::new(db.clone());
    assert!(matches!(
        sessions.associate_worktree("absent", worktree.clone(), worktree.root.clone()).await,
        Err(AgentError::Closed(id)) if id == "absent"
    ));
    store
        .create_session("source", &SessionConfig::default())
        .await
        .unwrap();
    for subtree in [
        directory.join("repo-wt-other"),
        worktree.root.join("../outside"),
    ] {
        assert!(
            sessions
                .associate_worktree("source", worktree.clone(), subtree)
                .await
                .is_err()
        );
    }
    let relative = WorktreeDirectory {
        repository: PathBuf::from("repo/.git"),
        root: worktree.root.clone(),
    };
    assert!(
        sessions
            .associate_worktree("source", relative, worktree.root.clone())
            .await
            .is_err()
    );
    #[cfg(unix)]
    {
        use std::{ffi::OsString, os::unix::ffi::OsStringExt};
        let invalid = WorktreeDirectory {
            repository: directory.join(OsString::from_vec(vec![0xff])),
            root: worktree.root.clone(),
        };
        assert!(
            sessions
                .associate_worktree("source", invalid, worktree.root.clone())
                .await
                .is_err()
        );
    }
    let connection = Connection::open(&database.0).unwrap();
    connection
        .execute_batch(
            "CREATE TRIGGER fail_worktree_usage BEFORE INSERT ON session_worktrees \
         BEGIN SELECT RAISE(ABORT, 'association storage failure'); END;",
        )
        .unwrap();
    assert!(
        sessions
            .associate_worktree("source", worktree.clone(), worktree.root.clone())
            .await
            .is_err()
    );
    assert!(sessions.worktree_directories().await.unwrap().is_empty());
    assert!(
        sessions
            .worktree_usages(worktree.clone())
            .await
            .unwrap()
            .is_empty()
    );
    connection
        .execute_batch("DROP TRIGGER fail_worktree_usage")
        .unwrap();
    sessions
        .associate_worktree("source", worktree.clone(), worktree.root.clone())
        .await
        .unwrap();
    connection
        .execute_batch(
            "CREATE TRIGGER fail_worktree_update BEFORE UPDATE ON session_worktrees \
         BEGIN SELECT RAISE(ABORT, 'association update failure'); END;",
        )
        .unwrap();
    assert!(
        sessions
            .associate_worktree("source", worktree.clone(), worktree.root.join("changed"))
            .await
            .is_err()
    );
    assert_eq!(
        sessions.worktree_usages(worktree.clone()).await.unwrap(),
        [WorktreeUsage {
            session_id: "source".into(),
            subtree: worktree.root,
        }]
    );
    connection
        .execute_batch("DROP TRIGGER fail_worktree_update")
        .unwrap();
    drop(connection);
    drop(sessions);
    store.close().await.unwrap();
    db.close().await.unwrap();
}

#[tokio::test]
async fn worktree_association_cannot_outlive_delete_or_creation_rollback() {
    let database = Database::new();
    let directory = database.0.parent().unwrap().canonicalize().unwrap();
    let root = rutis::Ctx::root().unwrap();
    (&root.plugin(FileStoragePlugin::new(vec![directory.clone()])))
        .await
        .unwrap();
    let worktree = WorktreeDirectory {
        repository: directory.join("repo/.git"),
        root: directory.join("repo-wt"),
    };
    std::fs::create_dir_all(&worktree.root).unwrap();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let sessions = SessionStore::new(db.clone(), root.clone(), 0);
    let store = SqliteTimelineStore::new(db.clone());
    store
        .create_session("source", &SessionConfig::default())
        .await
        .unwrap();
    let (associated, deleted) = tokio::join!(
        sessions.associate_worktree("source", worktree.clone(), worktree.root.clone()),
        sessions.delete_session("source"),
    );
    assert!(associated.is_ok() || matches!(associated, Err(AgentError::Closed(_))));
    assert!(deleted.unwrap());
    assert!(
        sessions
            .worktree_usages(worktree.clone())
            .await
            .unwrap()
            .is_empty()
    );
    assert!(matches!(
        sessions
            .associate_worktree("source", worktree.clone(), worktree.root.clone())
            .await,
        Err(AgentError::Closed(_))
    ));
    store
        .create_session("rollback", &SessionConfig::default())
        .await
        .unwrap();
    sessions
        .associate_worktree("rollback", worktree.clone(), worktree.root.clone())
        .await
        .unwrap();
    store.rollback_session("rollback").await.unwrap();
    assert!(
        sessions
            .worktree_usages(worktree.clone())
            .await
            .unwrap()
            .is_empty()
    );
    let directories: Vec<_> = sessions
        .worktree_directories()
        .await
        .unwrap()
        .into_iter()
        .map(|record| record.directory)
        .collect();
    assert_eq!(directories, [worktree]);
    let connection = Connection::open(&database.0).unwrap();
    assert!(
        connection
            .prepare("PRAGMA foreign_key_check")
            .unwrap()
            .query([])
            .unwrap()
            .next()
            .unwrap()
            .is_none()
    );
    drop(connection);
    drop(sessions);
    store.close().await.unwrap();
    db.close().await.unwrap();
    root.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_v32_store_upgrades_without_inventing_worktree_usage() {
    let database = Database::new();
    let connection = Connection::open(&database.0).unwrap();
    let mut statements = schema_of(32);
    statements.sort_by_key(|sql| sql.starts_with("CREATE INDEX"));
    for sql in statements {
        connection.execute_batch(&sql).unwrap();
    }
    connection
        .execute("INSERT INTO agent_store_format VALUES (32)", [])
        .unwrap();
    insert_documented_records(
        &connection,
        &BUSINESS_TABLES
            .iter()
            .copied()
            .filter(|table| !V33_TABLES.contains(table))
            .collect::<Vec<_>>(),
    );
    let before: Vec<_> = BUSINESS_TABLES
        .iter()
        .filter(|table| !V33_TABLES.contains(table))
        .map(|table| rows(&connection, table))
        .collect();
    drop(connection);
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    assert_eq!(db.upgraded_from(), Some(32));
    let sessions = SessionStore::new(db.clone(), rutis::Ctx::root().unwrap(), 0);
    assert!(sessions.worktree_directories().await.unwrap().is_empty());
    let store = SqliteTimelineStore::new(db.clone());
    drop(sessions);
    store.close().await.unwrap();
    db.close().await.unwrap();
    let connection = Connection::open(&database.0).unwrap();
    assert_eq!(schema(&connection), schema_of(STORE_FORMAT));
    assert_eq!(marker(&connection), [i64::from(STORE_FORMAT)]);
    let after: Vec<_> = BUSINESS_TABLES
        .iter()
        .filter(|table| !V33_TABLES.contains(table))
        .map(|table| rows(&connection, table))
        .collect();
    assert_eq!(after, before);
    assert!(rows(&connection, "session_worktrees").is_empty());
    drop(connection);
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    assert_eq!(db.upgraded_from(), None);
    db.close().await.unwrap();
    let incompatible = Database::new();
    let connection = Connection::open(&incompatible.0).unwrap();
    let mut statements = schema_of(31);
    statements.sort_by_key(|sql| sql.starts_with("CREATE INDEX"));
    for sql in statements {
        connection
            .execute_batch(&sql.replace("(version = 31)", "(version = 32)"))
            .unwrap();
    }
    for sql in V33_ADDITIONS {
        connection.execute_batch(sql).unwrap();
    }
    connection
        .execute("INSERT INTO agent_store_format VALUES (32)", [])
        .unwrap();
    drop(connection);
    let before = std::fs::read(&incompatible.0).unwrap();
    assert!(SqliteStorage::open_read_only(incompatible.0.clone()).is_err());
    assert!(SqliteStorage::open(incompatible.0.clone()).is_err());
    assert_eq!(std::fs::read(&incompatible.0).unwrap(), before);
}

/// A store main's v54 wrote (the worktree table without the recorded source)
/// opens on this revision: the v55 step adds the column, keeps the config and
/// the association facts, and leaves the historical origin unknown.
#[tokio::test]
async fn a_v54_store_upgrades_without_inventing_a_worktree_origin() {
    let database = Database::new();
    let connection = Connection::open(&database.0).unwrap();
    let mut statements = schema_of(54);
    statements.sort_by_key(|sql| sql.starts_with("CREATE INDEX"));
    for sql in statements {
        connection.execute_batch(&sql).unwrap();
    }
    connection
        .execute("INSERT INTO agent_store_format VALUES (54)", [])
        .unwrap();
    assert!(
        connection
            .query_row(
                "SELECT 1 FROM pragma_table_info('session_worktrees') WHERE name='source_cwd'",
                [],
                |_| Ok(()),
            )
            .is_err(),
        "a v54 store has no recorded source column"
    );
    let config = serde_json::to_string(&SessionConfig {
        model: dim_agent_types::ModelSelection {
            provider_id: "fixture".into(),
            model_id: "fixture".into(),
            capability_snapshot: None,
            config: None,
            metadata: Some(dim_agent_types::RequestMetadata {
                startup: Some(dim_agent_types::ModelStartup {
                    auto_compact_window: Some(120_000),
                    auto_compact_window_explicit: true,
                    ..Default::default()
                }),
                ..Default::default()
            }),
        },
        ..Default::default()
    })
    .unwrap();
    connection
        .execute(
            "INSERT INTO agents(agent_id, profile, is_default) VALUES ('agent', ?1, 1)",
            [r#"{"name":"agent","description":"","systemPrompt":"","tools":[]}"#],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO agent_sessions (session_id, config, created_at_ms, origin) VALUES ('historical', ?1, 1, 'client')",
            [&config],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO session_owners VALUES ('historical', 'agent', 3)",
            [],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO session_catalog VALUES ('historical', 1, NULL, '/work') ",
            [],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO worktree_directories VALUES ('/work/repo/.git', '/worktrees/abc234/repo', 1)",
            [],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO session_worktrees VALUES ('historical', '/work/repo/.git', '/worktrees/abc234/repo', '/worktrees/abc234/repo') ",
            [],
        )
        .unwrap();
    drop(connection);
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    assert_eq!(db.upgraded_from(), Some(54));
    let sessions = SessionStore::new(db.clone(), rutis::Ctx::root().unwrap(), 0);
    assert_eq!(
        sessions
            .session_config_text("historical")
            .await
            .unwrap()
            .as_deref(),
        Some(config.as_str()),
        "the upgrade keeps the stored configuration"
    );
    let directory = WorktreeDirectory {
        repository: "/work/repo/.git".into(),
        root: "/worktrees/abc234/repo".into(),
    };
    assert_eq!(
        sessions.worktree_usages(directory).await.unwrap().len(),
        1,
        "the association facts survive"
    );
    assert!(
        sessions
            .worktree_origins(
                &["historical".into()],
                std::sync::Arc::new(|| Box::pin(std::future::pending()))
            )
            .await
            .unwrap()
            .is_empty(),
        "a historical association records no origin and none is inferred"
    );
    drop(sessions);
    db.close().await.unwrap();
    let connection = Connection::open(&database.0).unwrap();
    assert_eq!(schema(&connection), schema_of(STORE_FORMAT));
    assert_eq!(marker(&connection), [i64::from(STORE_FORMAT)]);
}

/// A managed creation writes the directory, its association and the
/// last-used time in the Session's own transaction; a removal refuses while
/// the association remains and deletes the record only after the caller's
/// Git removal succeeded.
#[tokio::test]
async fn managed_creation_records_use_and_removal_refuses_an_association() {
    let database = Database::new();
    let directory = database.0.parent().unwrap().canonicalize().unwrap();
    let worktree = WorktreeDirectory {
        repository: directory.join("repo/.git"),
        root: directory.join("worktrees/abc234/repo"),
    };
    std::fs::create_dir_all(&worktree.root).unwrap();
    let root = rutis::Ctx::root().unwrap();
    (&root.plugin(FileStoragePlugin::new(vec![directory.clone()])))
        .await
        .unwrap();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let connection = Connection::open(&database.0).unwrap();
    connection
        .execute(
            "INSERT INTO agents(agent_id, profile, is_default) VALUES ('agent', ?1, 1)",
            [r#"{"name":"agent","description":"","systemPrompt":"","tools":[]}"#],
        )
        .unwrap();
    drop(connection);
    let sessions = SessionStore::new(db.clone(), root.clone(), 0);
    sessions
        .create_owned_session(
            "managed",
            &SessionConfig::default(),
            "agent",
            3,
            None,
            SessionOrigin::Client,
            Some(PreparedWorktree {
                directory: worktree.clone(),
                subtree: worktree.root.clone(),
                source: worktree.repository.parent().unwrap().to_path_buf(),
            }),
        )
        .await
        .unwrap();
    let records = sessions.worktree_directories().await.unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].directory, worktree);
    assert!(records[0].last_used_at_ms.is_some());
    assert_eq!(
        sessions.worktree_usages(worktree.clone()).await.unwrap(),
        [WorktreeUsage {
            session_id: "managed".into(),
            subtree: worktree.root.clone(),
        }]
    );
    let source = worktree.repository.parent().unwrap().to_path_buf();
    assert_eq!(
        sessions
            .worktree_origins(
                &["managed".into()],
                std::sync::Arc::new(|| Box::pin(std::future::pending()))
            )
            .await
            .unwrap(),
        [WorktreeOrigin {
            session_id: "managed".into(),
            repository: worktree.repository.clone(),
            root: worktree.root.clone(),
            source: source.clone(),
        }]
    );
    let plan: Vec<String> = Connection::open(&database.0)
        .unwrap()
        .prepare(
            "EXPLAIN QUERY PLAN SELECT session_id, repository, root, source_cwd \
             FROM session_worktrees \
             WHERE session_id IN (SELECT value FROM json_each(?1)) AND source_cwd IS NOT NULL \
             ORDER BY session_id, repository, root",
        )
        .unwrap()
        .query_map([r#"["managed"]"#], |row| row.get(3))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert!(
        plan.iter()
            .any(|step| step.contains("session_worktrees_origins")),
        "the origins read walks only the rows that recorded a source: {plan:?}"
    );

    // A discovery association records no source, so the Session has no origin.
    sessions
        .create_owned_session(
            "discovered",
            &SessionConfig::default(),
            "agent",
            3,
            None,
            SessionOrigin::Client,
            None,
        )
        .await
        .unwrap();
    sessions
        .associate_worktree("discovered", worktree.clone(), worktree.root.clone())
        .await
        .unwrap();
    assert_eq!(
        sessions
            .worktree_origins(
                &["managed".into(), "discovered".into()],
                std::sync::Arc::new(|| Box::pin(std::future::pending()))
            )
            .await
            .unwrap()
            .len(),
        1,
        "only the managed creation records a source"
    );
    assert!(sessions.delete_session("discovered").await.unwrap());

    let refused = sessions
        .remove_worktree(worktree.clone(), |_| Box::pin(async { Ok(()) }))
        .await;
    assert!(matches!(refused, Err(AgentError::InUse(_))));
    assert_eq!(
        sessions.worktree_directories().await.unwrap()[0].directory,
        worktree
    );

    assert!(sessions.delete_session("managed").await.unwrap());
    let records = sessions.worktree_directories().await.unwrap();
    assert_eq!(records.len(), 1);
    assert!(
        records[0].last_used_at_ms >= Some(0),
        "the delete records the moment the directory became a candidate"
    );

    // A stored Session whose cwd is under the root is as much a refusal as an
    // association: a fork copies the configuration without the association.
    let store = SqliteTimelineStore::new(db.clone());
    let manual = SessionConfig {
        cwd: worktree.root.join("manual").to_string_lossy().into_owned(),
        ..Default::default()
    };
    store.create_session("manual", &manual).await.unwrap();
    let refused = sessions
        .remove_worktree(worktree.clone(), |_| Box::pin(async { Ok(()) }))
        .await;
    assert!(
        matches!(&refused, Err(AgentError::InUse(message)) if message.contains("manual")),
        "{refused:?}"
    );
    assert!(sessions.delete_session("manual").await.unwrap());

    assert!(
        sessions
            .remove_worktree(worktree.clone(), |_| Box::pin(async { Ok(()) }))
            .await
            .unwrap()
    );
    assert!(sessions.worktree_directories().await.unwrap().is_empty());
    drop(sessions);
    db.close().await.unwrap();
    root.shutdown().await.unwrap();
}
