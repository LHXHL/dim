use super::*;
use crate::postgres_request_fixture as request_fixture;
use crate::storage::{
    PostgresTimelineStore,
    backup::lock_database,
    postgres::import::{import_locked, import_postgres},
};
use dim_agent_runtime::{StoredEvent, TimelineKey};
use dim_agent_types::{
    AgentEvent, BranchCreateAt, BranchCreateData, BranchSource, EventKind, InputMessageData,
    RecoverySnapshot,
};

async fn publish(store: &SqliteTimelineStore, key: &TimelineKey, kinds: Vec<EventKind>) {
    let head = store.head(key).await.unwrap();
    let end = head + kinds.len() as u64;
    let rows = (head + 1..)
        .zip(kinds)
        .map(|(sequence, kind)| StoredEvent {
            event: Arc::new(AgentEvent {
                id: format!("{}-{sequence}", key.branch_id),
                sequence,
                create_at: sequence,
                tags: None,
                parent_call_id: None,
                kind,
            }),
            trace: None,
            batch_end: end,
        })
        .collect();
    let (sent, done) = tokio::sync::oneshot::channel();
    store
        .append(key.clone(), rows, Box::new(move |r| sent.send(r).unwrap()))
        .unwrap();
    done.await.unwrap().unwrap();
}

async fn isolated_schema() -> (Arc<PostgresStorage>, String, url::Url) {
    let config =
        std::env::var_os("DIM_TEST_POSTGRES_URL_FILE").expect("DIM_TEST_POSTGRES_URL_FILE");
    let admin = PostgresStorage::open_url_file(Path::new(&config))
        .await
        .unwrap();
    let schema = format!("import_{}", uuid::Uuid::new_v4().simple());
    let admin_client = admin.client().await.unwrap();
    admin_client
        .batch_execute(&format!("CREATE SCHEMA {schema}"))
        .await
        .unwrap();
    let connection = std::fs::read_to_string(config).unwrap();
    let mut url = url::Url::parse(connection.trim()).expect("expected a PostgreSQL URI");
    url.query_pairs_mut()
        .append_pair("options", &format!("-csearch_path={schema}"));
    let pg = PostgresStorage::open(url.as_str()).await.unwrap();
    let client = pg.client().await.unwrap();
    assert_eq!(
        client
            .query_one("SELECT current_schema()::text", &[])
            .await
            .unwrap()
            .get::<_, String>(0),
        schema
    );
    (pg, schema, url)
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database URI in DIM_TEST_POSTGRES_URL_FILE"]
async fn sqlite_import_rolls_back_retries_and_keeps_history_and_shared_files() {
    let (pg, schema, _) = isolated_schema().await;
    let client = pg.client().await.unwrap();
    let fixture = Fixture::new().await;
    fixture.session("origin").await;
    fixture.session("fork").await;
    let database = fixture.home.join("dimcode.sqlite");
    let marker = fixture.home.join("dimcode.sqlite.session-store");
    assert!(
        import_postgres(&database, &pg)
            .await
            .unwrap_err()
            .to_string()
            .contains("lock")
    );
    let attachment = fixture
        .put("origin", CancellationToken::new())
        .await
        .unwrap();
    let main = TimelineKey {
        session_id: "origin".into(),
        branch_id: "main".into(),
    };
    let child = TimelineKey {
        branch_id: "child".into(),
        ..main.clone()
    };
    let input = || EventKind::InputMessage(InputMessageData::text("content\0保留", None));
    publish(
        &fixture.timeline,
        &main,
        (0..130).map(|_| input()).collect(),
    )
    .await;
    publish(
        &fixture.timeline,
        &main,
        vec![EventKind::BranchCreate(BranchCreateData {
            at: BranchCreateAt::Sequence { sequence: 130 },
            source: BranchSource::Host {
                operation_id: "fork".into(),
            },
            branch: "child".into(),
            prompt: "fork here".into(),
        })],
    )
    .await;
    publish(&fixture.timeline, &child, vec![input()]).await;
    let snapshot = RecoverySnapshot {
        sequence: 1,
        event_id: "child-1".into(),
        interpreter: "test".into(),
        state: "snapshot\0state".into(),
    };
    fixture
        .timeline
        .save_snapshot(&child, snapshot.clone())
        .await
        .unwrap();
    let history = fixture
        .timeline
        .read_page(&main, 0, 1000, 131)
        .await
        .unwrap();
    let child_history = fixture.timeline.read_page(&child, 0, 1, 1).await.unwrap();
    let log = fixture.home.join("command-output/origin/tools.log");
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    std::fs::write(&log, "original output").unwrap();
    fixture
        .files
        .register("origin".into(), log.clone())
        .await
        .unwrap();
    fixture.connection().execute_batch(
        "INSERT INTO session_grants VALUES ('origin','/tmp/import','dir','read');
         INSERT INTO session_file_owners SELECT 'fork',file_id FROM session_file_owners WHERE session_id='origin';
         INSERT INTO session_output_owners SELECT 'fork',path FROM session_output_owners WHERE session_id='origin';
         INSERT INTO worktree_directories VALUES('/repo','/checkout',NULL);
         INSERT INTO session_worktrees VALUES('origin','/repo','/checkout','/sub',NULL);
         INSERT INTO session_launch_keys VALUES('old-launch','fingerprint',NULL,NULL,NULL,1,7);
         INSERT INTO agents VALUES('existing','{}',1,NULL);
         INSERT INTO session_owners VALUES('origin','existing',4);
         UPDATE agent_sessions SET config=json_set(config,'$.collaborationRole','member'), leader_session_id='origin' WHERE session_id='fork';
         DELETE FROM session_catalog WHERE session_id='fork';"
    ).unwrap();
    fixture
        .connection()
        .execute(
            "INSERT INTO session_metadata VALUES('origin',7,?1,'manual')",
            ["title\0标题"],
        )
        .unwrap();
    fixture.files.close().await;
    fixture.timeline.close().await.unwrap();
    fixture.db.close().await.unwrap();

    // An independent target record, even without a live Session, prevents import.
    client
        .batch_execute("INSERT INTO worktree_directories VALUES ('occupied','occupied',NULL)")
        .await
        .unwrap();
    assert!(
        import_postgres(&database, &pg)
            .await
            .unwrap_err()
            .to_string()
            .contains("empty store")
    );
    client
        .batch_execute("DELETE FROM worktree_directories WHERE root='occupied'")
        .await
        .unwrap();
    // Reject COMMIT after the local marker has been written.
    client
        .batch_execute(
            "CREATE FUNCTION reject_import_commit() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN RAISE EXCEPTION 'test commit failure'; END $$;
             CREATE CONSTRAINT TRIGGER reject_import_commit AFTER INSERT ON sqlite_import
             DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_import_commit();",
        )
        .await
        .unwrap();
    assert!(import_postgres(&database, &pg).await.is_err());
    assert!(marker.is_file());
    let rolled_back: bool = client
        .query_one(
            "SELECT NOT EXISTS(SELECT 1 FROM agent_sessions)
             AND NOT EXISTS(SELECT 1 FROM session_files)
             AND NOT EXISTS(SELECT 1 FROM sqlite_import)",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert!(rolled_back);
    client
        .batch_execute("DROP FUNCTION reject_import_commit() CASCADE")
        .await
        .unwrap();
    // The retry proves there is no receipt, then fails before attempting another
    // commit. Normal SQLite can reopen after that confirmed rollback.
    let native = fixture.connection();
    native
        .execute(
            "UPDATE timeline_branches SET sequence=9 WHERE branch_id='child'",
            [],
        )
        .unwrap();
    assert!(import_postgres(&database, &pg).await.is_err());
    assert!(!marker.exists());
    SqliteStorage::open(database.clone())
        .unwrap()
        .close()
        .await
        .unwrap();
    native
        .execute(
            "UPDATE timeline_branches SET sequence=1 WHERE branch_id='child'",
            [],
        )
        .unwrap();
    // Release the source lease immediately after the target commits, before the
    // import command can finalize the local binding.
    {
        let path = database.canonicalize().unwrap();
        let _lease = lock_database(&path).unwrap();
        assert_eq!(import_locked(&path, &pg).await.unwrap(), 2);
    }
    let startup = SqliteStorage::open(database.clone()).err().unwrap();
    assert!(
        startup
            .to_string()
            .contains("pending PostgreSQL Session import")
    );
    assert_eq!(import_postgres(&database, &pg).await.unwrap(), 2);
    let imported = client
        .query_one(
            "SELECT (SELECT count(*) FROM sqlite_import), (SELECT count(*) FROM agent_sessions)",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(imported.get::<_, i64>(0), 1);
    assert_eq!(imported.get::<_, i64>(1), 2);
    assert_eq!(std::fs::read(&marker).unwrap().len(), 16);
    native
        .execute(
            "UPDATE session_metadata SET revision=8 WHERE session_id='origin'",
            [],
        )
        .unwrap();
    assert!(
        import_postgres(&database, &pg)
            .await
            .unwrap_err()
            .to_string()
            .contains("different SQLite snapshot")
    );
    let round_trip = PostgresTimelineStore::new(pg.clone());
    for (key, expected) in [(&main, &history), (&child, &child_history)] {
        let actual = round_trip
            .read_page(key, 0, 1000, expected.len() as u64)
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(actual).unwrap(),
            serde_json::to_value(expected).unwrap()
        );
    }
    assert_eq!(
        round_trip
            .latest_snapshot(&child, 1, "test")
            .await
            .unwrap()
            .unwrap()
            .state,
        snapshot.state
    );
    assert_eq!(round_trip.batch_end_at(&main, 1).await.unwrap(), 130);
    let title = client
        .query_one(
            "SELECT revision,title FROM session_metadata WHERE session_id='origin'",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(title.get::<_, i64>(0), 7);
    assert_eq!(title.get::<_, &[u8]>(1), "title\0标题".as_bytes());
    let preserved: bool = client.query_one(
        "SELECT EXISTS(SELECT 1 FROM session_grants WHERE path='/tmp/import' AND mode='read')
            AND EXISTS(SELECT 1 FROM session_launch_keys WHERE launch_id='old-launch' AND published AND session_id IS NULL)
            AND EXISTS(SELECT 1 FROM session_worktrees WHERE root='/checkout' AND source_cwd IS NULL)
            AND EXISTS(SELECT 1 FROM session_owners JOIN agents USING(agent_id) WHERE session_id='origin' AND is_default AND protocol_version=4)
            AND EXISTS(SELECT 1 FROM agent_sessions WHERE session_id='fork' AND is_member AND leader_session_id='origin')
            AND NOT EXISTS(SELECT 1 FROM session_catalog WHERE session_id='fork')", &[],
    ).await.unwrap().get(0);
    assert!(preserved);

    let files = Files::with_postgres(
        fixture.db.clone(),
        pg.clone(),
        fixture.root.clone(),
        0,
        Arc::new(Notify::new()),
    );
    for owner in ["origin", "fork"] {
        assert!(
            files
                .owns(owner.into(), attachment.path.clone())
                .await
                .unwrap()
        );
    }
    assert!(files.owns("fork".into(), log.clone()).await.unwrap());
    assert_eq!(std::fs::read(&attachment.path).unwrap(), b"pasted");
    let new_file = files
        .put(
            "fork".into(),
            "after.txt".into(),
            b"new".to_vec(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(
        files
            .owns("fork".into(), new_file.path.clone())
            .await
            .unwrap()
    );
    files.remove_output("fork").await.unwrap();
    round_trip.rollback_session("fork").await.unwrap();
    assert!(log.is_file());
    assert!(files.sweep().await);
    assert!(attachment.path.is_file());
    assert!(!new_file.path.exists());
    files.remove_output("origin").await.unwrap();
    round_trip.rollback_session("origin").await.unwrap();
    assert!(!log.exists());
    assert!(files.sweep().await);
    assert!(!attachment.path.exists() && !new_file.path.exists());
    files.close().await;
    round_trip.shutdown().await.unwrap();
    drop(native);
    fixture.close().await;
    client
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
}

async fn append_requests(store: &dyn TimelineStore, key: &TimelineKey, rows: &[StoredEvent]) {
    let (sent, done) = tokio::sync::oneshot::channel();
    store
        .append(
            key.clone(),
            rows.to_vec(),
            Box::new(move |r| sent.send(r).unwrap()),
        )
        .unwrap();
    done.await.unwrap().unwrap();
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database URI in DIM_TEST_POSTGRES_URL_FILE"]
async fn historical_sqlite_request_import_matches_direct_and_forks_own_their_cut() {
    for format in [57, 58] {
        let fixture = Fixture::new().await;
        let database = fixture.home.join("dimcode.sqlite");
        let key = TimelineKey {
            session_id: "origin".into(),
            branch_id: "main".into(),
        };
        fixture.session(&key.session_id).await;
        let (direct, reference, _) = isolated_schema().await;
        let direct_store = PostgresTimelineStore::new(direct.clone());
        direct_store
            .create_session(&key.session_id, &SessionConfig::default())
            .await
            .unwrap();
        for step in 0..4 {
            let mut batch = request_fixture::pair(step);
            // v57 retains the first key order for equal values. Feed both writers that wire form.
            batch[0].trace.as_mut().unwrap().original.kind = batch[0].event.kind.clone();
            append_requests(fixture.timeline.as_ref(), &key, &batch).await;
            append_requests(direct_store.as_ref(), &key, &batch).await;
        }
        let history = fixture.timeline.read(&key, 1..=8).await.unwrap();
        fixture.timeline.close().await.unwrap();
        fixture.db.close().await.unwrap();
        if format == 57 {
            fixture.connection().execute_batch("DROP TABLE agent_store_format; CREATE TABLE agent_store_format (version INTEGER NOT NULL PRIMARY KEY CHECK (version = 57)); INSERT INTO agent_store_format VALUES(57)").unwrap();
        }
        let before = std::fs::read(&database).unwrap();
        let (mut pg, schema, url) = isolated_schema().await;
        for attempt in 0..2 {
            if format == 58 && attempt == 1 {
                // Keep a real import receipt and file binding across the v2 to v3 admission.
                let client = pg.client().await.unwrap();
                request_fixture::legacy_rows(&client, 2, &history).await;
                drop(client);
                drop(pg);
                pg = PostgresStorage::open(url.as_str()).await.unwrap();
            }
            assert_eq!(import_postgres(&database, &pg).await.unwrap(), 1);
            assert_eq!(std::fs::read(&database).unwrap(), before);
            assert_eq!(
                fixture
                    .connection()
                    .query_row("SELECT version FROM agent_store_format", [], |r| r
                        .get::<_, u32>(0))
                    .unwrap(),
                format
            );
        }
        let other = Fixture::new().await;
        other.timeline.close().await.unwrap();
        other.db.close().await.unwrap();
        assert!(
            import_postgres(&other.home.join("dimcode.sqlite"), &pg)
                .await
                .is_err()
        );
        other.close().await;
        let client = pg.client().await.unwrap();
        for table in [
            "timeline_events",
            "timeline_payloads",
            "timeline_branches",
            "timeline_request_content",
        ] {
            let diff = client.query_one(&format!("SELECT count(*) FROM ((SELECT * FROM {table} EXCEPT ALL SELECT * FROM {reference}.{table}) UNION ALL (SELECT * FROM {reference}.{table} EXCEPT ALL SELECT * FROM {table})) delta"),&[]).await.unwrap();
            assert_eq!(diff.get::<_, i64>(0), 0, "{table}");
        }
        let store = PostgresTimelineStore::new(pg.clone());
        let fork = TimelineKey {
            session_id: "fork".into(),
            ..key.clone()
        };
        pg.fork_session(
            &key.session_id,
            &fork.session_id,
            4,
            &pg.session_config_text(&key.session_id)
                .await
                .unwrap()
                .unwrap(),
        )
        .await
        .unwrap();
        direct_store
            .create_session(&fork.session_id, &SessionConfig::default())
            .await
            .unwrap();
        for pair in history[..4].as_chunks::<2>().0 {
            append_requests(direct_store.as_ref(), &fork, pair).await;
        }
        let cut = client.query_one(&format!("SELECT NOT EXISTS(SELECT * FROM timeline_request_content WHERE session_id='fork' EXCEPT ALL SELECT * FROM {reference}.timeline_request_content WHERE session_id='fork')"), &[]).await.unwrap();
        assert!(
            cut.get::<_, bool>(0),
            "fork retained content beyond the cut"
        );
        let (remove, keep, end) = if format == 57 {
            (&key, &fork, 4)
        } else {
            (&fork, &key, 8)
        };
        store.rollback_session(&remove.session_id).await.unwrap();
        let remaining = client
            .query_one(
                "SELECT count(*) FROM timeline_request_content WHERE session_id=$1",
                &[&remove.session_id],
            )
            .await
            .unwrap();
        assert_eq!(remaining.get::<_, i64>(0), 0);
        assert_eq!(
            serde_json::to_vec(&store.read(keep, 1..=end).await.unwrap()).unwrap(),
            serde_json::to_vec(&history[..end as usize]).unwrap()
        );
        assert_eq!(
            serde_json::to_vec(&store.trace(keep, 3).await.unwrap()).unwrap(),
            serde_json::to_vec(&history[2].trace).unwrap()
        );
        store.shutdown().await.unwrap();
        direct_store.shutdown().await.unwrap();
        client
            .batch_execute(&format!("DROP SCHEMA {schema},{reference} CASCADE"))
            .await
            .unwrap();
        fixture.close().await;
    }
}
