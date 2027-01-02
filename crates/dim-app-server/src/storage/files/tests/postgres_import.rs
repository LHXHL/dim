use super::*;
use crate::content_encoding_fixture::stored_content_text;
use crate::postgres_request_fixture as request_fixture;
use crate::storage::{
    PostgresTimelineStore,
    backup::lock_database,
    postgres::import::{import_locked, import_postgres},
};
use dim_agent_capabilities::timeline_tree::SessionTreeExt;
use dim_agent_runtime::{
    AgentBuilder, AgentConfig, BranchDirectoryState, StoredEvent, TimelineKey,
    TimelineStoreBinding, TimelineTrace, TraceStep,
    testing::{MinimalHost, store_records},
};
use dim_agent_types::{
    AgentEvent, BranchCreateAt, BranchCreateData, BranchEndedData, BranchSource, EventDraft,
    EventKind, InputMessageData, RecoverySnapshot,
};

async fn publish_records(
    store: &SqliteTimelineStore,
    key: &TimelineKey,
    kinds: Vec<(EventKind, Option<TimelineTrace>)>,
) {
    let head = store.head(key).await.unwrap();
    let end = head + kinds.len() as u64;
    let rows = (head + 1..)
        .zip(kinds)
        .map(|(sequence, (kind, trace))| StoredEvent {
            event: Arc::new(AgentEvent {
                id: format!("{}-{sequence}", key.branch_id),
                sequence,
                create_at: sequence,
                tags: None,
                parent_call_id: None,
                kind,
            }),
            trace,
            batch_end: end,
        })
        .collect();
    let (sent, done) = tokio::sync::oneshot::channel();
    store
        .append(key.clone(), rows, Box::new(move |r| sent.send(r).unwrap()))
        .unwrap();
    done.await.unwrap().unwrap();
}

async fn publish(store: &SqliteTimelineStore, key: &TimelineKey, kinds: Vec<EventKind>) {
    publish_records(
        store,
        key,
        kinds.into_iter().map(|kind| (kind, None)).collect(),
    )
    .await;
}

async fn empty_schema() -> (String, url::Url) {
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
    (schema, url)
}

async fn isolated_schema() -> (Arc<PostgresStorage>, String, url::Url) {
    let (schema, url) = empty_schema().await;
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
async fn legacy_jobs_do_not_block_resuming_the_original_postgres_import() {
    let fixture = Fixture::new().await;
    fixture.session("origin").await;
    fixture.files.close().await;
    fixture.timeline.close().await.unwrap();
    fixture.db.close().await.unwrap();
    let database = fixture.home.join("dimcode.sqlite");
    let marker = fixture.home.join("dimcode.sqlite.session-store");
    fixture.connection().execute_batch(
        r#"INSERT INTO settings_documents VALUES ('user/schedule',1,'{"jobs":[{"id":"legacy"}]}','test');
           DROP TABLE plugin_records;
           DROP TABLE agent_store_format;
           CREATE TABLE agent_store_format (version INTEGER NOT NULL PRIMARY KEY CHECK (version = 75));
           INSERT INTO agent_store_format VALUES (75);"#,
    ).unwrap();
    let (schema, url) = empty_schema().await;
    let config = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(config.path(), url.as_str()).unwrap();
    let pg = PostgresStorage::prepare_url_file(config.path())
        .await
        .unwrap();
    let error = import_postgres(&database, &pg).await.unwrap_err();
    assert!(error.to_string().contains("original home"), "{error}");
    assert!(!marker.exists());
    let tables: i64 = pg
        .client()
        .await
        .unwrap()
        .query_one(
            "SELECT count(*) FROM pg_tables WHERE schemaname=current_schema()",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(tables, 0);
    pg.admit().await.unwrap();
    crate::storage::binding::begin_import(&database, pg.store_id()).unwrap();
    let pending = std::fs::read(&marker).unwrap();
    assert_eq!(import_postgres(&database, &pg).await.unwrap(), 1);
    let bound = std::fs::read(&marker).unwrap();
    assert_eq!(bound, pending[1..]);
    std::fs::write(&marker, pending).unwrap();
    assert_eq!(import_postgres(&database, &pg).await.unwrap(), 1);
    assert_eq!(std::fs::read(&marker).unwrap(), bound);
    assert_eq!(import_postgres(&database, &pg).await.unwrap(), 1);
    std::fs::remove_file(&marker).unwrap();
    assert_eq!(import_postgres(&database, &pg).await.unwrap(), 1);
    assert_eq!(std::fs::read(&marker).unwrap(), bound);
    pg.client()
        .await
        .unwrap()
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
    fixture.close().await;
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
    let trace_for = |id: &str, handler: &str| TimelineTrace {
        event_id: id.into(),
        original: EventDraft::new(EventKind::InputMessage(InputMessageData::text(
            "before\0原始",
            None,
        ))),
        steps: vec![TraceStep {
            handler: handler.into(),
            result: Some(EventDraft::new(input())),
        }],
    };
    let batch_trace = trace_for("main-129", "cross-128-boundary");
    let page_two_trace = trace_for("main-131", "second-page");
    publish_records(
        &fixture.timeline,
        &main,
        (1..=130)
            .map(|sequence| (input(), (sequence == 129).then(|| batch_trace.clone())))
            .collect(),
    )
    .await;
    publish_records(
        &fixture.timeline,
        &main,
        vec![(
            EventKind::BranchCreate(BranchCreateData {
                replace: false,
                creation_key: None,
                at: BranchCreateAt::Sequence { sequence: 130 },
                source: BranchSource::Host {
                    operation_id: "fork".into(),
                },
                branch: "child".into(),
                prompt: "fork here".into(),
                title: None,
            }),
            Some(page_two_trace.clone()),
        )],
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
        .read_stored_page(&main, 0, 1000, 131)
        .await
        .unwrap();
    let child_history = fixture
        .timeline
        .read_stored_page(&child, 0, 1, 1)
        .await
        .unwrap();
    publish(
        &fixture.timeline,
        &main,
        vec![EventKind::BranchCreate(BranchCreateData {
            replace: false,
            creation_key: None,
            at: BranchCreateAt::Sequence { sequence: 131 },
            source: BranchSource::Host {
                operation_id: "titled".into(),
            },
            branch: "titled".into(),
            prompt: "titled prompt\nsecond line".into(),
            title: Some("ci watch".into()),
        })],
    )
    .await;
    let titled_history = fixture
        .timeline
        .read_stored_page(&main, 0, 1000, 132)
        .await
        .unwrap();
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

    fixture
        .connection()
        .execute(
            "INSERT INTO settings_documents VALUES ('user/schedule',1,?1,'test'),
                ('user/private',1,'{\"token\":\"local-only-fixture\"}','test')",
            [r#"{"jobs":[{"id":"existing"}]}"#],
        )
        .unwrap();
    let reason = import_postgres(&database, &pg)
        .await
        .unwrap_err()
        .to_string();
    assert!(reason.contains("original home"), "{reason}");
    assert!(!marker.exists());
    fixture
        .connection()
        .execute_batch(
            "INSERT INTO plugin_records VALUES ('scheduler','',2,''),('scheduler','job/a',1,'job'),
          ('scheduler','loop/b',2,'loop'), ('scheduler','run/c',2,'run'),
          ('other','',1,''),('other','key',1,'source')",
        )
        .unwrap();
    client
        .batch_execute("INSERT INTO plugin_records VALUES ('other','',3,'')")
        .await
        .unwrap();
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
             AND NOT EXISTS(SELECT 1 FROM sqlite_import)
             AND NOT EXISTS(SELECT 1 FROM plugin_records WHERE store='scheduler')",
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
    let copied = client
        .query(
            "SELECT store,key,revision,body FROM plugin_records ORDER BY store,key",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(copied.len(), 5);
    assert!(client.query_one(
        "SELECT to_regclass('settings_documents') IS NULL AND to_regclass('providers') IS NULL
         AND NOT EXISTS(SELECT 1 FROM plugin_records WHERE body LIKE '%local-only-fixture%')",
        &[],
    ).await.unwrap().get::<_,bool>(0));
    assert_eq!(copied[0].get::<_, i64>(2), 3);
    assert_eq!(copied[1].get::<_, i64>(2), 2);
    assert_eq!(copied[2].get::<_, &str>(3), "job");
    assert_eq!(copied[3].get::<_, &str>(3), "loop");
    assert_eq!(copied[4].get::<_, &str>(3), "run");
    native
        .execute(
            "UPDATE plugin_records SET body='changed' WHERE key='job/a'",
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
    native
        .execute("UPDATE plugin_records SET body='job' WHERE key='job/a'", [])
        .unwrap();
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
        let actual = dim_agent_runtime::testing::store_records(
            round_trip.as_ref(),
            key,
            1..=expected.len() as u64,
        )
        .await
        .unwrap();
        assert_eq!(
            serde_json::to_value(&actual).unwrap(),
            serde_json::to_value(expected).unwrap()
        );
    }
    assert_eq!(
        serde_json::to_value(round_trip.trace(&main, 129).await.unwrap()).unwrap(),
        serde_json::to_value(Some(&batch_trace)).unwrap()
    );
    assert_eq!(
        serde_json::to_value(round_trip.trace(&main, 131).await.unwrap()).unwrap(),
        serde_json::to_value(Some(&page_two_trace)).unwrap()
    );
    assert_eq!(round_trip.batch_end_at(&main, 129).await.unwrap(), 130);
    assert_eq!(round_trip.batch_end_at(&main, 131).await.unwrap(), 131);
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
    assert_eq!(
        client
            .query_one("SELECT version FROM dim_store_format WHERE singleton", &[],)
            .await
            .unwrap()
            .get::<_, i32>(0),
        crate::storage::postgres::FORMAT
    );
    let titled = store_records(round_trip.as_ref(), &main, 1..=132)
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&titled).unwrap(),
        serde_json::to_value(&titled_history).unwrap()
    );
    let titled_event = titled
        .iter()
        .find(|r| matches!(&r.event.kind, EventKind::BranchCreate(data) if data.branch == "titled"))
        .unwrap();
    match &titled_event.event.kind {
        EventKind::BranchCreate(data) => {
            assert_eq!(data.title.as_deref(), Some("ci watch"));
            assert_eq!(data.prompt, "titled prompt\nsecond line");
        }
        _ => unreachable!(),
    }
    let titled_branch = round_trip
        .branches("origin")
        .await
        .unwrap()
        .into_iter()
        .find(|branch| branch.info.id == "titled")
        .unwrap();
    assert_eq!(titled_branch.info.parent.as_deref(), Some("main"));
    assert_eq!(titled_branch.info.branch_point, Some(131));
    assert_eq!(titled_branch.info.create_anchor, Some(132));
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

fn input_event() -> EventKind {
    EventKind::InputMessage(InputMessageData::text("content\0保留", None))
}

fn untitled_create(at: u64, branch: &str, prompt: &str) -> EventKind {
    create_line(at, branch, prompt, None)
}

fn create_line(at: u64, branch: &str, prompt: &str, title: Option<&str>) -> EventKind {
    EventKind::BranchCreate(BranchCreateData {
        replace: false,
        creation_key: None,
        at: BranchCreateAt::Sequence { sequence: at },
        source: BranchSource::Host {
            operation_id: "fork".into(),
        },
        branch: branch.into(),
        prompt: prompt.into(),
        title: title.map(str::to_owned),
    })
}

fn schema_url(config: &std::path::Path, schema: &str) -> String {
    let connection = std::fs::read_to_string(config).unwrap();
    let mut url = url::Url::parse(connection.trim()).expect("expected a PostgreSQL URI");
    url.query_pairs_mut()
        .append_pair("options", &format!("-csearch_path={schema}"));
    url.into()
}

async fn schema_fixture(prefix: &str) -> (Arc<PostgresStorage>, String, String) {
    let config =
        std::env::var_os("DIM_TEST_POSTGRES_URL_FILE").expect("DIM_TEST_POSTGRES_URL_FILE");
    let config = std::path::Path::new(&config);
    let schema = format!("{prefix}_{}", uuid::Uuid::new_v4().simple());
    let connection = std::fs::read_to_string(config).unwrap();
    let (admin, task) = tokio_postgres::connect(connection.trim(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(task);
    admin
        .batch_execute(&format!("CREATE SCHEMA {schema}"))
        .await
        .unwrap();
    drop(admin);
    let url = schema_url(config, &schema);
    let pg = PostgresStorage::open(&url).await.unwrap();
    (pg, schema, url)
}

async fn append_postgres(pg: &Arc<PostgresStorage>, key: &TimelineKey, kinds: Vec<EventKind>) {
    let mut client = pg.client().await.unwrap();
    let tx = client.transaction().await.unwrap();
    let head: i64 = tx
        .query_one(
            "SELECT sequence FROM timeline_branches WHERE session_id=$1 AND branch_id=$2",
            &[&key.session_id, &key.branch_id],
        )
        .await
        .unwrap()
        .get(0);
    let end = head as u64 + kinds.len() as u64;
    let events = (head as u64 + 1..)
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
        .collect::<Vec<_>>();
    crate::storage::postgres::append_batch(&tx, key, &events)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

async fn create_postgres_session(pg: &Arc<PostgresStorage>, id: &str) {
    let timeline = PostgresTimelineStore::new(pg.clone());
    timeline
        .create_session(id, &SessionConfig::default())
        .await
        .unwrap();
    timeline.shutdown().await.unwrap();
}

fn downgrade_v62_to_legacy(connection: &rusqlite::Connection) {
    use rusqlite::OptionalExtension;
    let is_v62 = connection
        .query_row(
            "SELECT 1 FROM pragma_table_info('timeline_events') WHERE name='uuid_id'",
            [],
            |_| Ok(()),
        )
        .optional()
        .unwrap()
        .is_some();
    if !is_v62 {
        return;
    }
    let decode = |uuid_id: i64, bytes: &[u8]| -> String {
        if uuid_id == 1 {
            uuid::Uuid::from_bytes(bytes.try_into().unwrap())
                .as_hyphenated()
                .to_string()
        } else {
            String::from_utf8(bytes.to_vec()).unwrap()
        }
    };
    type EventRow = (
        String,
        String,
        i64,
        i64,
        String,
        String,
        i64,
        Option<Vec<u8>>,
        i64,
        i64,
    );
    type SnapshotRow = (String, String, i64, String, i64, Vec<u8>, String);
    let events: Vec<EventRow> = connection
        .prepare(
            "SELECT session_id, branch_id, sequence, last_sequence, kind, body, \
                 uuid_id, event_id, context_render, context_state FROM timeline_events",
        )
        .unwrap()
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
                row.get(7)?,
                row.get(8)?,
                row.get(9)?,
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let snapshots: Vec<SnapshotRow> = connection
        .prepare(
            "SELECT session_id, branch_id, sequence, interpreter, uuid_id, event_id, state \
             FROM timeline_snapshots",
        )
        .unwrap()
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let output_ids: Vec<(String, i64, Vec<u8>, String, i64, i64)> = connection
        .prepare(
            "SELECT session_id, uuid_id, event_id, branch_id, physical_sequence, logical_sequence \
             FROM timeline_output_ids",
        )
        .unwrap()
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let has_encoding = connection
        .query_row(
            "SELECT 1 FROM pragma_table_info('timeline_content') WHERE name='encoding'",
            [],
            |_| Ok(()),
        )
        .optional()
        .unwrap()
        .is_some();
    let content: Vec<(String, String, String, rusqlite::types::Value, i64)> =
        if has_encoding {
            connection
            .prepare(
                "SELECT session_id, lower(hex(hash)), kind, body, encoding FROM timeline_content",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
        } else {
            connection
                .prepare("SELECT session_id, lower(hex(hash)), kind, body FROM timeline_content")
                .unwrap()
                .query_map([], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, 0))
                })
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
    let array_elements: Vec<(String, String, i64, String, Option<i64>)> = connection
        .prepare(
            "SELECT session_id, lower(hex(array_id)), element_index, lower(hex(content_ref)), array_length \
             FROM timeline_array_elements",
        )
        .unwrap()
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    connection
        .execute_batch(
            "PRAGMA foreign_keys=OFF;
             DROP INDEX IF EXISTS timeline_member_nodes_by_session;
             DROP TABLE plugin_records;
             DROP TABLE IF EXISTS workspace_grants;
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
             DROP INDEX IF EXISTS timeline_history_anchors;
             DROP INDEX IF EXISTS timeline_events_by_kind;
             DROP INDEX IF EXISTS timeline_policy_turns;
             DROP TRIGGER IF EXISTS timeline_text_delete;
             DROP TABLE IF EXISTS timeline_text;
             DROP TABLE IF EXISTS timeline_text_fts;
             DROP TABLE IF EXISTS timeline_text_watermarks;
             DROP TABLE IF EXISTS timeline_output_ids;
             DROP TABLE IF EXISTS timeline_array_elements;
             DROP TABLE IF EXISTS timeline_content;
             DROP TABLE IF EXISTS timeline_snapshots;
             DROP TABLE IF EXISTS timeline_events;
             CREATE TABLE timeline_content (session_id TEXT NOT NULL, hash TEXT NOT NULL, kind TEXT NOT NULL, body TEXT NOT NULL, PRIMARY KEY (session_id, hash), FOREIGN KEY (session_id) REFERENCES agent_sessions(session_id));
             CREATE TABLE timeline_events (session_id TEXT NOT NULL, branch_id TEXT NOT NULL, sequence INTEGER NOT NULL CHECK (sequence > 0), last_sequence INTEGER NOT NULL CHECK (last_sequence >= sequence), kind TEXT NOT NULL, body TEXT NOT NULL, event_id TEXT, context_render INTEGER NOT NULL DEFAULT 0, context_state INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (session_id, branch_id, sequence), FOREIGN KEY (session_id, branch_id) REFERENCES timeline_branches(session_id, branch_id));
             CREATE TABLE timeline_snapshots (session_id TEXT NOT NULL, branch_id TEXT NOT NULL, sequence INTEGER NOT NULL CHECK (sequence > 0), interpreter TEXT NOT NULL, event_id TEXT NOT NULL, state TEXT NOT NULL, PRIMARY KEY (session_id, branch_id, interpreter, sequence), FOREIGN KEY (session_id, branch_id, sequence) REFERENCES timeline_events(session_id, branch_id, sequence));
             CREATE INDEX timeline_events_by_id ON timeline_events(session_id, event_id) WHERE event_id IS NOT NULL;
             CREATE INDEX timeline_events_branch_interrupts ON timeline_events(session_id, branch_id, sequence) WHERE kind = 'stop/interrupt' AND json_extract(body, '$.record.event.data.scope') = 'branch';
             CREATE INDEX timeline_events_requests ON timeline_events(session_id, branch_id, kind, coalesce(json_extract(body,'$.record.event.data.request_id'),json_extract(body,'$.request_id')), sequence) WHERE coalesce(json_extract(body,'$.record.event.data.request_id'),json_extract(body,'$.request_id')) IS NOT NULL;
             CREATE INDEX timeline_events_inputs ON timeline_events(session_id, branch_id, kind, json_extract(body,'$.record.event.data.input_id'), sequence) WHERE json_extract(body,'$.record.event.data.input_id') IS NOT NULL;
             CREATE INDEX timeline_events_users ON timeline_events(session_id, branch_id, kind, json_type(body,'$.record.event.data.user'), sequence) WHERE json_type(body,'$.record.event.data.user') IS NOT NULL;
             CREATE INDEX timeline_input_submissions ON timeline_events(session_id, branch_id, json_extract(body, '$.record.event.data.submission_id'), sequence) WHERE kind = 'input/message';
             CREATE INDEX timeline_events_turns ON timeline_events(session_id,branch_id,kind,coalesce(json_extract(body,'$.record.event.data.turn_id'),json_extract(body,'$.turn_id')),sequence) WHERE coalesce(json_extract(body,'$.record.event.data.turn_id'),json_extract(body,'$.turn_id')) IS NOT NULL;
             CREATE INDEX timeline_events_scopes ON timeline_events(session_id,branch_id,kind,json_extract(body,'$.record.event.data.scope.kind'),json_extract(body,'$.record.event.data.scope.timeline'),json_extract(body,'$.record.event.data.scope.id'),json_extract(body,'$.record.event.data.status'),sequence) WHERE kind='context/scope';
             CREATE INDEX timeline_events_source_positions ON timeline_events(session_id,branch_id,kind,json_extract(body,'$.record.event.data.epoch'),json_extract(body,'$.record.event.data.current.at.branch'),json_extract(body,'$.record.event.data.current.at.sequence'),sequence) WHERE kind='context-usage/recovered';
             CREATE INDEX timeline_events_context ON timeline_events(session_id, branch_id, sequence) WHERE context_render = 1 OR context_state = 1;
             CREATE TABLE timeline_array_elements (session_id TEXT NOT NULL, array_id TEXT NOT NULL, element_index INTEGER NOT NULL CHECK(element_index >= 0), content_ref TEXT NOT NULL, array_length INTEGER, PRIMARY KEY(session_id, array_id, element_index), CHECK((element_index = 0 AND array_length IS NOT NULL AND array_length > 0) OR (element_index > 0 AND array_length IS NULL)));
             CREATE TABLE timeline_output_ids (session_id TEXT NOT NULL,event_id TEXT NOT NULL,branch_id TEXT NOT NULL,physical_sequence INTEGER NOT NULL CHECK(physical_sequence > 0),logical_sequence INTEGER NOT NULL CHECK(logical_sequence >= physical_sequence),PRIMARY KEY(session_id,event_id));
             CREATE INDEX timeline_output_ids_by_position ON timeline_output_ids(session_id,branch_id,physical_sequence,logical_sequence,event_id);
             CREATE TABLE timeline_text (id INTEGER PRIMARY KEY, session_id TEXT NOT NULL, branch_id TEXT NOT NULL, sequence INTEGER NOT NULL, physical_sequence INTEGER NOT NULL, property TEXT NOT NULL, partition_key TEXT NOT NULL, UNIQUE(session_id, branch_id, sequence, property));
             CREATE INDEX timeline_text_partition ON timeline_text(session_id, branch_id, property, partition_key, sequence);
             CREATE VIRTUAL TABLE timeline_text_fts USING fts5(text, content='', contentless_delete=1, detail=none, tokenize='trigram case_sensitive 1');
             CREATE TRIGGER timeline_text_delete AFTER DELETE ON timeline_text BEGIN DELETE FROM timeline_text_fts WHERE rowid=old.id; END;
             CREATE TABLE timeline_text_tails (session_id TEXT NOT NULL, branch_id TEXT NOT NULL, request_id TEXT NOT NULL, tail TEXT NOT NULL, PRIMARY KEY(session_id, branch_id, request_id));",
        )
        .unwrap();
    for (session, hash, kind, body, encoding) in content {
        let body = stored_content_text(body, encoding);
        connection
            .execute(
                "INSERT INTO timeline_content(session_id, hash, kind, body) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![session, hash, kind, body],
            )
            .unwrap();
    }
    for (session, branch, seq, last, kind, body, uuid_id, event_id, render, state) in events {
        let id = event_id.map(|bytes| decode(uuid_id, &bytes));
        connection
            .execute(
                "INSERT INTO timeline_events VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                rusqlite::params![session, branch, seq, last, kind, body, id, render, state],
            )
            .unwrap();
    }
    for (session, branch, seq, interpreter, uuid_id, event_id, state) in snapshots {
        let id = decode(uuid_id, &event_id);
        connection
            .execute(
                "INSERT INTO timeline_snapshots VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![session, branch, seq, interpreter, id, state],
            )
            .unwrap();
    }
    for (session, uuid_id, event_id, branch, physical, logical) in output_ids {
        let id = decode(uuid_id, &event_id);
        connection
            .execute(
                "INSERT INTO timeline_output_ids VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![session, id, branch, physical, logical],
            )
            .unwrap();
    }
    for (session, array_id, element_index, content_ref, array_length) in array_elements {
        connection
            .execute(
                "INSERT INTO timeline_array_elements VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![session, array_id, element_index, content_ref, array_length],
            )
            .unwrap();
    }
    connection.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
}

fn rewrite_sqlite_format(path: &std::path::Path, version: u32, drop_launch_keys: bool) {
    let connection = rusqlite::Connection::open(path).unwrap();
    if version < crate::storage::STORE_FORMAT {
        downgrade_v62_to_legacy(&connection);
    }
    if version <= 60 {
        connection
            .execute_batch(
                "CREATE INDEX IF NOT EXISTS timeline_tool_use_starts ON timeline_events(session_id, json_extract(body, '$.record.event.data.request_id'), json_extract(body, '$.record.event.data.call_id')) WHERE branch_id = 'main' AND kind = 'step/tool-use-start';
                 CREATE INDEX IF NOT EXISTS timeline_events_positions ON timeline_events(session_id, branch_id, kind, sequence) WHERE kind IN ('turn/start', 'context/compaction-start', 'context/compaction');",
            )
            .unwrap();
    }
    if drop_launch_keys {
        connection
            .execute_batch("DROP TABLE session_launch_keys")
            .unwrap();
    }
    let create = format!(
        "CREATE TABLE agent_store_format (version INTEGER NOT NULL PRIMARY KEY CHECK (version = {version}))"
    );
    connection
        .execute_batch(&format!(
            "DROP TABLE agent_store_format; {create}; INSERT INTO agent_store_format VALUES ({version});"
        ))
        .unwrap();
}

fn source_hash(path: &std::path::Path) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    digest.update(std::fs::read(path).unwrap());
    digest.finalize().to_vec()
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
async fn postgres_upgrades_a_format_one_store_and_keeps_titled_lines() {
    let (pg, schema, url) = schema_fixture("upgrade").await;
    let main = TimelineKey {
        session_id: "upgrade".into(),
        branch_id: "main".into(),
    };
    let old_line = TimelineKey {
        branch_id: "old-line".into(),
        ..main.clone()
    };
    let titled = TimelineKey {
        branch_id: "titled".into(),
        ..main.clone()
    };
    create_postgres_session(&pg, "upgrade").await;
    append_postgres(
        &pg,
        &main,
        vec![
            input_event(),
            untitled_create(1, "old-line", "first line\nsecond line"),
        ],
    )
    .await;
    append_postgres(&pg, &old_line, vec![input_event()]).await;
    let store_id = pg.store_id().to_owned();
    let timeline = PostgresTimelineStore::new(pg.clone());
    let old_history = store_records(timeline.as_ref(), &main, 1..=2)
        .await
        .unwrap();
    timeline.shutdown().await.unwrap();
    drop(timeline);
    pg.client()
        .await
        .unwrap()
        .batch_execute(
            "ALTER TABLE timeline_branches DROP COLUMN title;
             ALTER TABLE timeline_events DROP COLUMN request_refs;
             DROP TABLE timeline_request_content;
             DROP TABLE plugin_records;
             UPDATE dim_store_format SET version=1",
        )
        .await
        .unwrap();
    drop(pg);

    let upgraded = PostgresStorage::open(&url).await.unwrap();
    assert_eq!(upgraded.store_id(), store_id);
    let client = upgraded.client().await.unwrap();
    assert_eq!(
        client
            .query_one("SELECT version FROM dim_store_format WHERE singleton", &[],)
            .await
            .unwrap()
            .get::<_, i32>(0),
        crate::storage::postgres::FORMAT
    );
    let timeline = PostgresTimelineStore::new(upgraded.clone());
    let history = store_records(timeline.as_ref(), &main, 1..=old_history.len() as u64)
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&history).unwrap(),
        serde_json::to_value(&old_history).unwrap()
    );
    let untitled_event = history
        .iter()
        .find(|record| matches!(&record.event.kind, EventKind::BranchCreate(data) if data.branch == "old-line"))
        .unwrap();
    match &untitled_event.event.kind {
        EventKind::BranchCreate(data) => {
            assert_eq!(data.title, None);
            assert_eq!(data.prompt, "first line\nsecond line");
        }
        _ => unreachable!(),
    }
    let head = timeline.head(&main).await.unwrap();
    append_postgres(
        &upgraded,
        &main,
        vec![EventKind::BranchCreate(BranchCreateData {
            replace: false,
            creation_key: None,
            at: BranchCreateAt::Sequence { sequence: head },
            source: BranchSource::Host {
                operation_id: "titled".into(),
            },
            branch: "titled".into(),
            prompt: "full prompt\nsecond line".into(),
            title: Some("ci watch".into()),
        })],
    )
    .await;
    append_postgres(&upgraded, &titled, vec![input_event()]).await;
    timeline.shutdown().await.unwrap();
    drop(timeline);
    drop(client);
    drop(upgraded);

    let reopened = PostgresStorage::open(&url).await.unwrap();
    assert_eq!(reopened.store_id(), store_id);
    let timeline = PostgresTimelineStore::new(reopened.clone());
    let main_history = store_records(timeline.as_ref(), &main, 1..=head + 1)
        .await
        .unwrap();
    let titled_event = main_history
        .iter()
        .find(|record| matches!(&record.event.kind, EventKind::BranchCreate(data) if data.branch == "titled"))
        .unwrap();
    match &titled_event.event.kind {
        EventKind::BranchCreate(data) => {
            assert_eq!(data.title.as_deref(), Some("ci watch"));
            assert_eq!(data.prompt, "full prompt\nsecond line");
        }
        _ => unreachable!(),
    }
    let titled_branch = timeline
        .branches("upgrade")
        .await
        .unwrap()
        .into_iter()
        .find(|branch| branch.info.id == "titled")
        .unwrap();
    assert_eq!(titled_branch.info.parent.as_deref(), Some("main"));
    assert_eq!(titled_branch.info.branch_point, Some(head));
    assert_eq!(titled_branch.info.create_anchor, Some(head + 1));
    assert_eq!(
        store_records(timeline.as_ref(), &titled, 1..=1)
            .await
            .unwrap()
            .len(),
        1
    );
    timeline.shutdown().await.unwrap();
    let client = reopened.client().await.unwrap();
    let unsupported = crate::storage::postgres::FORMAT + 1;
    client
        .batch_execute(&format!(
            "UPDATE dim_store_format SET version={unsupported}"
        ))
        .await
        .unwrap();
    let error = PostgresStorage::open(&url)
        .await
        .err()
        .expect("future format must be refused");
    assert!(error.to_string().contains(&format!("v{unsupported}")));
    assert!(error.to_string().contains("supported formats"));
    client
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
    drop(client);
    drop(reopened);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a disposable PostgreSQL database URI in DIM_TEST_POSTGRES_URL_FILE"]
async fn postgres_upgrades_a_format_two_store_written_before_the_title_step() {
    let (pg, schema, url) = schema_fixture("format2").await;
    let main = TimelineKey {
        session_id: "format2".into(),
        branch_id: "main".into(),
    };
    create_postgres_session(&pg, "format2").await;
    let provider_tool = EventKind::ProviderTool(dim_agent_types::ProviderToolData {
        turn_id: "t1".into(),
        request_id: "r1".into(),
        call: dim_agent_types::ProviderToolOutput {
            call_id: "call-1".into(),
            name: "web_search".into(),
            input: serde_json::json!({"query": "rust"})
                .as_object()
                .unwrap()
                .clone(),
            output: serde_json::json!({"status": "completed"})
                .as_object()
                .unwrap()
                .clone(),
            is_error: false,
        },
    });
    append_postgres(
        &pg,
        &main,
        vec![
            input_event(),
            untitled_create(1, "line-a", "first line\nsecond line"),
            untitled_create(1, "line-b", "另一个名字\nsecond line"),
            untitled_create(1, "line-c", "third line"),
            provider_tool.clone(),
        ],
    )
    .await;
    let store_id = pg.store_id().to_owned();
    let timeline = PostgresTimelineStore::new(pg.clone());
    let old_history = store_records(timeline.as_ref(), &main, 1..=5)
        .await
        .unwrap();
    timeline.shutdown().await.unwrap();
    drop(timeline);
    pg.client()
        .await
        .unwrap()
        .batch_execute(
            "ALTER TABLE timeline_branches DROP COLUMN title;
             ALTER TABLE timeline_events DROP COLUMN request_refs;
             DROP TABLE timeline_request_content;
             DROP TABLE plugin_records;
             UPDATE dim_store_format SET version=2",
        )
        .await
        .unwrap();
    let client = pg.client().await.unwrap();
    assert_eq!(store_format_version(&client).await, 2);
    assert_eq!(
        title_column_count(&client).await,
        0,
        "a format 2 store has no title column"
    );
    let (session, branch, sequence, source, body): (String, String, i64, i16, Vec<u8>) = {
        let row = client
            .query_one(
                "SELECT p.session_id,p.branch_id,p.sequence,p.source,p.body
                 FROM timeline_payloads p JOIN timeline_events e
                   ON e.session_id=p.session_id AND e.branch_id=p.branch_id AND e.sequence=p.sequence
                 WHERE e.kind='branch/create' AND e.session_id='format2' AND p.sequence=4",
                &[],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1), row.get(2), row.get(3), row.get(4))
    };
    client
        .execute(
            "DELETE FROM timeline_payloads WHERE session_id=$1 AND branch_id=$2 AND sequence=$3 AND source=$4",
            &[&session, &branch, &sequence, &source],
        )
        .await
        .unwrap();
    drop(client);
    drop(pg);

    let error = PostgresStorage::open(&url)
        .await
        .err()
        .expect("a child without its creation body aborts the upgrade");
    assert!(error.to_string().contains("without its branch/create fact"));
    let (client, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap();
    let task = tokio::spawn(connection);
    assert_eq!(
        store_format_version(&client).await,
        2,
        "a failed backfill publishes no marker"
    );
    assert_eq!(
        title_column_count(&client).await,
        0,
        "a failed backfill adds no column"
    );
    client
        .execute(
            "INSERT INTO timeline_payloads(session_id,branch_id,sequence,source,body) VALUES($1,$2,$3,$4,$5)",
            &[&session, &branch, &sequence, &source, &body],
        )
        .await
        .unwrap();
    drop(client);
    task.await.unwrap().unwrap();

    let upgraded = PostgresStorage::open(&url).await.unwrap();
    assert_eq!(upgraded.store_id(), store_id);
    let timeline = PostgresTimelineStore::new(upgraded.clone());
    let lines = timeline.branches("format2").await.unwrap();
    for (line, title) in [
        ("line-a", "first line"),
        ("line-b", "另一个名字"),
        ("line-c", "third line"),
    ] {
        assert_eq!(directory_title(&lines, line).as_deref(), Some(title));
    }
    let client = upgraded.client().await.unwrap();
    assert_eq!(
        store_format_version(&client).await,
        crate::storage::postgres::FORMAT
    );
    assert_eq!(title_column_count(&client).await, 1);
    let check: String = client
        .query_one(
            "SELECT pg_get_constraintdef(oid) FROM pg_constraint
             WHERE conrelid='timeline_branches'::regclass AND conname='timeline_branches_title'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert!(check.contains("branch_id"), "{check}");
    assert!(check.contains("title IS NULL"), "{check}");
    let history = store_records(timeline.as_ref(), &main, 1..=5)
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&history).unwrap(),
        serde_json::to_value(&old_history).unwrap(),
        "the upgrade keeps every id and fact"
    );
    let read_tool = history
        .iter()
        .find(|record| matches!(&record.event.kind, EventKind::ProviderTool(_)))
        .expect("the #1835 event reads back");
    assert_eq!(read_tool.event.kind, provider_tool);
    timeline.shutdown().await.unwrap();
    drop(timeline);
    let corrupted = client
        .execute(
            "UPDATE timeline_payloads p SET body=convert_to('{}','UTF8')
             FROM timeline_events e
             WHERE p.session_id=e.session_id AND p.branch_id=e.branch_id AND p.sequence=e.sequence
               AND e.kind='branch/create' AND e.session_id='format2'",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(corrupted as usize, 3, "every creation body is unreadable");
    drop(client);
    drop(upgraded);

    let reopened = PostgresStorage::open(&url).await.unwrap();
    assert_eq!(reopened.store_id(), store_id);
    let timeline = PostgresTimelineStore::new(reopened.clone());
    let lines = timeline.branches("format2").await.unwrap();
    assert_eq!(
        directory_title(&lines, "line-b").as_deref(),
        Some("另一个名字"),
        "a second open reads the backfilled names and no creation body"
    );
    timeline.shutdown().await.unwrap();
    drop(timeline);
    let client = reopened.client().await.unwrap();
    let unsupported = crate::storage::postgres::FORMAT + 1;
    client
        .batch_execute(&format!(
            "UPDATE dim_store_format SET version={unsupported}"
        ))
        .await
        .unwrap();
    let error = PostgresStorage::open(&url)
        .await
        .err()
        .expect("future format must be refused");
    assert!(
        matches!(&error, dim_agent_runtime::AgentError::Storage(_)),
        "{error:?}"
    );
    assert!(
        error.to_string().contains(&format!(
            "unsupported PostgreSQL Session store format v{unsupported}"
        )),
        "{error}"
    );
    client
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
    drop(client);
    drop(reopened);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a disposable PostgreSQL database URI in DIM_TEST_POSTGRES_URL_FILE"]
async fn postgres_upgrades_a_format_three_store_written_by_main_and_keeps_request_content() {
    let (pg, schema, url) = schema_fixture("format3").await;
    let main = TimelineKey {
        session_id: "format3".into(),
        branch_id: "main".into(),
    };
    create_postgres_session(&pg, "format3").await;
    let timeline = PostgresTimelineStore::new(pg.clone());
    let requests = request_fixture::pair(0);
    append_requests(timeline.as_ref(), &main, &requests).await;
    append_postgres(
        &pg,
        &main,
        vec![
            untitled_create(2, "line-a", "first line\nsecond line"),
            untitled_create(2, "line-b", "另一个名字\nsecond line"),
        ],
    )
    .await;
    let store_id = pg.store_id().to_owned();
    let old_history = store_records(timeline.as_ref(), &main, 1..=4)
        .await
        .unwrap();
    timeline.shutdown().await.unwrap();
    drop(timeline);
    let client = pg.client().await.unwrap();
    client
        .batch_execute(
            "ALTER TABLE timeline_branches DROP COLUMN title;
             DROP TABLE plugin_records;
             UPDATE dim_store_format SET version=3",
        )
        .await
        .unwrap();
    assert_eq!(store_format_version(&client).await, 3);
    assert_eq!(
        title_column_count(&client).await,
        0,
        "a format 3 store has no title column"
    );
    let references: i64 = client
        .query_one(
            "SELECT count(*) FROM timeline_events WHERE session_id='format3' AND request_refs IS NOT NULL",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(references, 2, "the fixture carries the request migration");
    let content = request_content(&client).await;
    assert!(
        !content.is_empty(),
        "the fixture stores deduplicated request content"
    );
    let (branch, sequence, source, body): (String, i64, i16, Vec<u8>) = {
        let row = client
            .query_one(
                "SELECT p.branch_id,p.sequence,p.source,p.body FROM timeline_payloads p JOIN timeline_events e
                   ON e.session_id=p.session_id AND e.branch_id=p.branch_id AND e.sequence=p.sequence
                 WHERE e.kind='branch/create' AND e.session_id='format3' AND e.branch_id='main'
                   AND e.sequence=(SELECT min(sequence) FROM timeline_events WHERE session_id='format3' AND kind='branch/create')",
                &[],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1), row.get(2), row.get(3))
    };
    drop(client);
    drop(pg);

    let (client, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap();
    let task = tokio::spawn(connection);
    client
        .execute(
            "DELETE FROM timeline_payloads WHERE session_id='format3' AND branch_id=$1 AND sequence=$2 AND source=$3",
            &[&branch, &sequence, &source],
        )
        .await
        .unwrap();
    drop(client);
    task.await.unwrap().unwrap();

    let error = PostgresStorage::open(&url)
        .await
        .err()
        .expect("a child without its creation body aborts the upgrade");
    assert!(
        error.to_string().contains("without its branch/create fact"),
        "{error}"
    );
    let (client, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap();
    let task = tokio::spawn(connection);
    assert_eq!(
        store_format_version(&client).await,
        3,
        "a failed backfill publishes no marker"
    );
    assert_eq!(
        title_column_count(&client).await,
        0,
        "a failed backfill adds no column"
    );
    assert_eq!(
        request_content(&client).await,
        content,
        "a failed backfill keeps the request content"
    );
    client
        .execute(
            "INSERT INTO timeline_payloads(session_id,branch_id,sequence,source,body) VALUES('format3',$1,$2,$3,$4)",
            &[&branch, &sequence, &source, &body],
        )
        .await
        .unwrap();
    drop(client);
    task.await.unwrap().unwrap();

    let upgraded = PostgresStorage::open(&url).await.unwrap();
    assert_eq!(upgraded.store_id(), store_id);
    let timeline = PostgresTimelineStore::new(upgraded.clone());
    let lines = timeline.branches("format3").await.unwrap();
    assert_eq!(
        directory_title(&lines, "line-a").as_deref(),
        Some("first line")
    );
    assert_eq!(
        directory_title(&lines, "line-b").as_deref(),
        Some("另一个名字")
    );
    let client = upgraded.client().await.unwrap();
    assert_eq!(
        store_format_version(&client).await,
        crate::storage::postgres::FORMAT
    );
    assert_eq!(title_column_count(&client).await, 1);
    let check: String = client
        .query_one(
            "SELECT pg_get_constraintdef(oid) FROM pg_constraint
             WHERE conrelid='timeline_branches'::regclass AND conname='timeline_branches_title'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert!(check.contains("branch_id"), "{check}");
    assert!(check.contains("title IS NULL"), "{check}");
    let history = store_records(timeline.as_ref(), &main, 1..=4)
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&history).unwrap(),
        serde_json::to_value(&old_history).unwrap(),
        "the upgrade keeps every id and fact"
    );
    assert_eq!(
        serde_json::to_vec(&timeline.trace(&main, 1).await.unwrap()).unwrap(),
        serde_json::to_vec(&requests[0].trace).unwrap()
    );
    assert_eq!(
        request_content(&client).await,
        content,
        "the upgrade keeps the deduplicated request content"
    );
    timeline.shutdown().await.unwrap();
    drop(timeline);
    let corrupted = client
        .execute(
            "UPDATE timeline_payloads p SET body=convert_to('{}','UTF8')
             FROM timeline_events e
             WHERE p.session_id=e.session_id AND p.branch_id=e.branch_id AND p.sequence=e.sequence
               AND e.kind='branch/create' AND e.session_id='format3'",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(corrupted as usize, 2, "every creation body is unreadable");
    drop(client);
    drop(upgraded);

    let reopened = PostgresStorage::open(&url).await.unwrap();
    let timeline = PostgresTimelineStore::new(reopened.clone());
    let lines = timeline.branches("format3").await.unwrap();
    assert_eq!(
        directory_title(&lines, "line-b").as_deref(),
        Some("另一个名字"),
        "a second open reads the backfilled names and no creation body"
    );
    timeline.shutdown().await.unwrap();
    drop(timeline);
    let client = reopened.client().await.unwrap();
    assert_eq!(request_content(&client).await, content);
    client
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
    drop(client);
    drop(reopened);
}

async fn request_content(
    client: &tokio_postgres::Client,
) -> Vec<(String, String, String, Option<String>, Vec<u8>)> {
    client
        .query(
            "SELECT session_id,hash,kind,parent,body FROM timeline_request_content ORDER BY hash",
            &[],
        )
        .await
        .unwrap()
        .into_iter()
        .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3), row.get(4)))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a disposable PostgreSQL database URI in DIM_TEST_POSTGRES_URL_FILE"]
async fn a_format_one_line_is_named_by_its_prompt_on_a_cold_restore() {
    let (pg, schema, url) = schema_fixture("title_restore").await;
    let main = TimelineKey {
        session_id: "legacy".into(),
        branch_id: "main".into(),
    };
    create_postgres_session(&pg, "legacy").await;
    append_postgres(
        &pg,
        &main,
        vec![
            input_event(),
            untitled_create(1, "old-line", "first line\nsecond line"),
            EventKind::BranchEnded(BranchEndedData {
                branch: "old-line".into(),
                end_event: 1,
                source: BranchSource::Host {
                    operation_id: "session.branch_end".into(),
                },
                ancestor: None,
            }),
        ],
    )
    .await;
    let store_id = pg.store_id().to_owned();
    pg.client()
        .await
        .unwrap()
        .batch_execute(
            "ALTER TABLE timeline_branches DROP COLUMN title;
             ALTER TABLE timeline_events DROP COLUMN request_refs;
             DROP TABLE timeline_request_content;
             DROP TABLE plugin_records;
             UPDATE dim_store_format SET version=1",
        )
        .await
        .unwrap();
    drop(pg);

    let upgraded = PostgresStorage::open(&url).await.unwrap();
    assert_eq!(upgraded.store_id(), store_id);
    let timeline = PostgresTimelineStore::new(upgraded.clone());
    let mut builder = AgentBuilder::new(AgentConfig::default());
    dim_agent_capabilities::defaults::mock_hosts(&mut builder);
    dim_agent_capabilities::defaults::install(&mut builder);
    builder.timeline_store(TimelineStoreBinding::new(timeline.clone()));
    let host = MinimalHost::start(&builder).await.unwrap();
    let session = host
        .restore_session("legacy".into(), Default::default())
        .await
        .unwrap();
    let lines = session.directory();
    let line = lines
        .iter()
        .find(|line| line.info.id == "old-line")
        .expect("the ended line is in the directory");
    assert_eq!(line.state, BranchDirectoryState::Ended);
    assert_eq!(line.info.title.as_deref(), Some("first line"));
    host.close().await.unwrap();
    timeline.shutdown().await.unwrap();
    upgraded
        .client()
        .await
        .unwrap()
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
    drop(upgraded);
}

async fn store_format_version(client: &tokio_postgres::Client) -> i32 {
    client
        .query_one("SELECT version FROM dim_store_format WHERE singleton", &[])
        .await
        .unwrap()
        .get(0)
}

async fn title_column_count(client: &tokio_postgres::Client) -> i64 {
    client
        .query_one(
            "SELECT count(*) FROM information_schema.columns
             WHERE table_schema=current_schema() AND table_name='timeline_branches'
               AND column_name='title'",
            &[],
        )
        .await
        .unwrap()
        .get(0)
}

fn directory_title(lines: &[dim_agent_runtime::StoredBranch], line: &str) -> Option<String> {
    lines
        .iter()
        .find(|entry| entry.info.id == line)
        .unwrap_or_else(|| panic!("{line} is missing: {lines:?}"))
        .info
        .title
        .clone()
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database URI in DIM_TEST_POSTGRES_URL_FILE"]
async fn postgres_keeps_nul_titles_across_upgrade_create_import_and_fork() {
    let (pg, schema, url) = schema_fixture("nul").await;
    let main = TimelineKey {
        session_id: "nul-titles".into(),
        branch_id: "main".into(),
    };
    create_postgres_session(&pg, "nul-titles").await;
    append_postgres(
        &pg,
        &main,
        vec![
            input_event(),
            create_line(1, "nul-title", "prompt", Some("nul\0title")),
            untitled_create(1, "nul-prompt", "nul\0prompt\nsecond line"),
        ],
    )
    .await;
    let store_id = pg.store_id().to_owned();
    pg.client()
        .await
        .unwrap()
        .batch_execute(
            "ALTER TABLE timeline_branches DROP COLUMN title;
             ALTER TABLE timeline_events DROP COLUMN request_refs;
             DROP TABLE timeline_request_content;
             DROP TABLE plugin_records;
             UPDATE dim_store_format SET version=1",
        )
        .await
        .unwrap();
    drop(pg);

    let upgraded = PostgresStorage::open(&url).await.unwrap();
    assert_eq!(upgraded.store_id(), store_id);
    let timeline = PostgresTimelineStore::new(upgraded.clone());
    let lines = timeline.branches("nul-titles").await.unwrap();
    assert_eq!(
        directory_title(&lines, "nul-title").as_deref(),
        Some("nul\0title")
    );
    assert_eq!(
        directory_title(&lines, "nul-prompt").as_deref(),
        Some("nul\0prompt")
    );
    let head = timeline.head(&main).await.unwrap();
    append_postgres(
        &upgraded,
        &main,
        vec![create_line(
            head,
            "nul-create",
            "prompt",
            Some("create\0title"),
        )],
    )
    .await;
    timeline.shutdown().await.unwrap();
    drop(timeline);
    drop(upgraded);

    let reopened = PostgresStorage::open(&url).await.unwrap();
    assert_eq!(reopened.store_id(), store_id);
    let timeline = PostgresTimelineStore::new(reopened.clone());
    let at = timeline.head(&main).await.unwrap();
    let config = serde_json::to_string(&SessionConfig::default()).unwrap();
    reopened
        .fork_session(
            "nul-titles",
            "nul-titles-copy",
            crate::storage::fork_chain::ForkPoint::Root(at),
            &config,
            false,
        )
        .await
        .unwrap();
    let lines = timeline.branches("nul-titles-copy").await.unwrap();
    for (line, title) in [
        ("nul-title", "nul\0title"),
        ("nul-prompt", "nul\0prompt"),
        ("nul-create", "create\0title"),
    ] {
        assert_eq!(directory_title(&lines, line).as_deref(), Some(title));
    }
    timeline.shutdown().await.unwrap();
    drop(timeline);
    reopened
        .client()
        .await
        .unwrap()
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
    drop(reopened);

    let fixture = Fixture::new().await;
    fixture.session("origin").await;
    let origin = TimelineKey {
        session_id: "origin".into(),
        branch_id: "main".into(),
    };
    publish(
        &fixture.timeline,
        &origin,
        vec![
            input_event(),
            create_line(1, "nul-title", "prompt", Some("nul\0title")),
            untitled_create(1, "nul-prompt", "nul\0prompt\nsecond line"),
        ],
    )
    .await;
    fixture.timeline.close().await.unwrap();
    fixture.db.close().await.unwrap();
    let database = fixture.home.join("dimcode.sqlite");

    let (pg58, schema58, _) = schema_fixture("nul58").await;
    assert_eq!(import_postgres(&database, &pg58).await.unwrap(), 1);
    let imported = PostgresTimelineStore::new(pg58.clone());
    let lines = imported.branches("origin").await.unwrap();
    assert_eq!(
        directory_title(&lines, "nul-title").as_deref(),
        Some("nul\0title")
    );
    assert_eq!(
        directory_title(&lines, "nul-prompt").as_deref(),
        Some("nul\0prompt")
    );
    imported.shutdown().await.unwrap();
    drop(imported);
    pg58.client()
        .await
        .unwrap()
        .batch_execute(&format!("DROP SCHEMA {schema58} CASCADE"))
        .await
        .unwrap();
    drop(pg58);

    fixture.close().await;

    let fixture = Fixture::new().await;
    fixture.session("origin").await;
    let origin = TimelineKey {
        session_id: "origin".into(),
        branch_id: "main".into(),
    };
    publish(
        &fixture.timeline,
        &origin,
        vec![
            input_event(),
            create_line(1, "nul-title", "prompt", Some("nul\0title")),
            untitled_create(1, "nul-prompt", "nul\0prompt\nsecond line"),
        ],
    )
    .await;
    fixture.timeline.close().await.unwrap();
    fixture.db.close().await.unwrap();
    let database = fixture.home.join("dimcode.sqlite");
    rewrite_sqlite_format(&database, 57, false);
    let connection = rusqlite::Connection::open(&database).unwrap();
    connection
        .execute(
            "UPDATE timeline_branches SET info=json_remove(info,'$.title')",
            [],
        )
        .unwrap();
    drop(connection);
    let (pg57, schema57, _) = schema_fixture("nul57").await;
    assert_eq!(import_postgres(&database, &pg57).await.unwrap(), 1);
    let imported = PostgresTimelineStore::new(pg57.clone());
    let lines = imported.branches("origin").await.unwrap();
    assert_eq!(
        directory_title(&lines, "nul-title").as_deref(),
        Some("nul\0title")
    );
    assert_eq!(
        directory_title(&lines, "nul-prompt").as_deref(),
        Some("nul\0prompt")
    );
    imported.shutdown().await.unwrap();
    drop(imported);
    pg57.client()
        .await
        .unwrap()
        .batch_execute(&format!("DROP SCHEMA {schema57} CASCADE"))
        .await
        .unwrap();
    drop(pg57);
    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a disposable PostgreSQL database URI in DIM_TEST_POSTGRES_URL_FILE"]
async fn postgres_backfills_format_one_titles_in_batches_and_a_second_open_skips_them() {
    const LINES: usize = 130;
    let (pg, schema, url) = schema_fixture("largeupgrade").await;
    let main = TimelineKey {
        session_id: "large".into(),
        branch_id: "main".into(),
    };
    create_postgres_session(&pg, "large").await;
    let large_prompt = format!("large prompt\n{}", "payload ".repeat(1024));
    let mut events = vec![input_event()];
    for index in 0..LINES {
        let line = format!("line-{index}");
        events.push(if index % 2 == 0 {
            create_line(1, &line, "prompt", Some(&format!("line {index}")))
        } else {
            untitled_create(1, &line, &large_prompt)
        });
        events.push(EventKind::BranchEnded(BranchEndedData {
            branch: line,
            end_event: 1,
            source: BranchSource::Host {
                operation_id: "session.branch_end".into(),
            },
            ancestor: None,
        }));
    }
    append_postgres(&pg, &main, events).await;
    let store_id = pg.store_id().to_owned();
    pg.client()
        .await
        .unwrap()
        .batch_execute(
            "ALTER TABLE timeline_branches DROP COLUMN title;
             ALTER TABLE timeline_events DROP COLUMN request_refs;
             DROP TABLE timeline_request_content;
             DROP TABLE plugin_records;
             UPDATE dim_store_format SET version=1",
        )
        .await
        .unwrap();
    drop(pg);

    let (client, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap();
    let task = tokio::spawn(connection);
    let (session, branch, sequence, source, body): (String, String, i64, i16, Vec<u8>) = {
        let row = client
            .query_one(
                "SELECT p.session_id,p.branch_id,p.sequence,p.source,p.body
                 FROM timeline_payloads p JOIN timeline_events e
                   ON e.session_id=p.session_id AND e.branch_id=p.branch_id AND e.sequence=p.sequence
                 WHERE e.kind='branch/create' AND e.session_id='large'
                 ORDER BY p.sequence OFFSET 64 LIMIT 1",
                &[],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1), row.get(2), row.get(3), row.get(4))
    };
    client
        .execute(
            "DELETE FROM timeline_payloads WHERE session_id=$1 AND branch_id=$2 AND sequence=$3 AND source=$4",
            &[&session, &branch, &sequence, &source],
        )
        .await
        .unwrap();

    let error = PostgresStorage::open(&url)
        .await
        .err()
        .expect("a child without its creation body aborts the upgrade");
    assert!(error.to_string().contains("without its branch/create fact"));
    let version: i32 = client
        .query_one("SELECT version FROM dim_store_format WHERE singleton", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(version, 1, "a failed backfill publishes no marker");
    let columns: i64 = client
        .query_one(
            "SELECT count(*) FROM information_schema.columns
             WHERE table_schema=current_schema() AND table_name='timeline_branches'
               AND column_name='title'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(columns, 0, "a failed backfill adds no column");
    client
        .execute(
            "INSERT INTO timeline_payloads(session_id,branch_id,sequence,source,body) VALUES($1,$2,$3,$4,$5)",
            &[&session, &branch, &sequence, &source, &body],
        )
        .await
        .unwrap();
    drop(client);
    task.await.unwrap().unwrap();

    let upgraded = PostgresStorage::open(&url).await.unwrap();
    assert_eq!(upgraded.store_id(), store_id);
    let timeline = PostgresTimelineStore::new(upgraded.clone());
    let lines = timeline.branches("large").await.unwrap();
    assert_eq!(lines.len(), LINES + 1);
    for (index, title) in [
        (0, "line 0".to_string()),
        (1, "large prompt".to_string()),
        (64, "line 64".to_string()),
        (65, "large prompt".to_string()),
        (LINES - 1, "large prompt".to_string()),
    ] {
        assert_eq!(
            directory_title(&lines, &format!("line-{index}")),
            Some(title)
        );
    }
    timeline.shutdown().await.unwrap();
    drop(timeline);

    let client = upgraded.client().await.unwrap();
    let corrupted = client
        .execute(
            "UPDATE timeline_payloads p SET body=convert_to('{}','UTF8')
             FROM timeline_events e
             WHERE p.session_id=e.session_id AND p.branch_id=e.branch_id AND p.sequence=e.sequence
               AND e.kind='branch/create' AND e.session_id='large'",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        corrupted as usize, LINES,
        "every creation body is unreadable"
    );
    drop(client);
    drop(upgraded);

    let reopened = PostgresStorage::open(&url).await.unwrap();
    assert_eq!(reopened.store_id(), store_id);
    let timeline = PostgresTimelineStore::new(reopened.clone());
    let lines = timeline.branches("large").await.unwrap();
    assert_eq!(lines.len(), LINES + 1);
    assert_eq!(
        directory_title(&lines, "line-64").as_deref(),
        Some("line 64")
    );
    let mut builder = AgentBuilder::new(AgentConfig::default());
    dim_agent_capabilities::defaults::mock_hosts(&mut builder);
    dim_agent_capabilities::defaults::install(&mut builder);
    builder.timeline_store(TimelineStoreBinding::new(timeline.clone()));
    let host = MinimalHost::start(&builder).await.unwrap();
    let session = host
        .restore_session("large".into(), Default::default())
        .await
        .unwrap();
    let lines = session.directory();
    for (line, title) in [
        ("line-0", "line 0"),
        ("line-1", "large prompt"),
        ("line-129", "large prompt"),
    ] {
        let entry = lines
            .iter()
            .find(|entry| entry.info.id == line)
            .expect("the ended line is in the directory");
        assert_eq!(entry.state, BranchDirectoryState::Ended);
        assert_eq!(entry.info.title.as_deref(), Some(title));
    }
    host.close().await.unwrap();
    timeline.shutdown().await.unwrap();
    drop(timeline);
    reopened
        .client()
        .await
        .unwrap()
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
    drop(reopened);
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database URI in DIM_TEST_POSTGRES_URL_FILE"]
async fn sqlite_v57_source_imports_directly() {
    let fixture = Fixture::new().await;
    fixture.session("origin").await;
    let main = TimelineKey {
        session_id: "origin".into(),
        branch_id: "main".into(),
    };
    let child = TimelineKey {
        branch_id: "child".into(),
        ..main.clone()
    };
    publish(
        &fixture.timeline,
        &main,
        vec![
            input_event(),
            untitled_create(1, "child", "first line\nsecond line"),
        ],
    )
    .await;
    publish(&fixture.timeline, &child, vec![input_event()]).await;
    let head = fixture.timeline.head(&main).await.unwrap();
    let history = fixture
        .timeline
        .read_stored_page(&main, 0, 1000, head)
        .await
        .unwrap();
    let child_history = fixture
        .timeline
        .read_stored_page(&child, 0, 1, 1)
        .await
        .unwrap();
    fixture.timeline.close().await.unwrap();
    fixture.db.close().await.unwrap();
    let database = fixture.home.join("dimcode.sqlite");
    rewrite_sqlite_format(&database, 57, false);
    let before = source_hash(&database);
    let (pg, schema, _) = schema_fixture("v57").await;
    assert_eq!(import_postgres(&database, &pg).await.unwrap(), 1);
    assert_eq!(source_hash(&database), before);
    assert_eq!(
        SqliteStorage::open_read_only(database.clone()).unwrap().1,
        57
    );
    let client = pg.client().await.unwrap();
    let counts = client
        .query_one(
            "SELECT (SELECT count(*) FROM agent_sessions),
                    (SELECT count(*) FROM timeline_branches),
                    (SELECT count(*) FROM timeline_events)",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(counts.get::<_, i64>(0), 1);
    assert_eq!(counts.get::<_, i64>(1), 2);
    assert_eq!(
        counts.get::<_, i64>(2),
        (history.len() + child_history.len()) as i64
    );
    let round_trip = PostgresTimelineStore::new(pg.clone());
    for (key, expected) in [(&main, &history), (&child, &child_history)] {
        let actual = store_records(round_trip.as_ref(), key, 1..=expected.len() as u64)
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(actual).unwrap(),
            serde_json::to_value(expected).unwrap()
        );
    }
    round_trip.shutdown().await.unwrap();
    drop(client);
    pg.client()
        .await
        .unwrap()
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
    drop(pg);
    fixture.close().await;
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database URI in DIM_TEST_POSTGRES_URL_FILE"]
async fn sqlite_v58_source_imports_directly() {
    let fixture = Fixture::new().await;
    fixture.session("origin").await;
    let main = TimelineKey {
        session_id: "origin".into(),
        branch_id: "main".into(),
    };
    let child = TimelineKey {
        branch_id: "child".into(),
        ..main.clone()
    };
    publish(
        &fixture.timeline,
        &main,
        vec![
            input_event(),
            untitled_create(1, "child", "first line\nsecond line"),
        ],
    )
    .await;
    publish(&fixture.timeline, &child, vec![input_event()]).await;
    let head = fixture.timeline.head(&main).await.unwrap();
    let history = fixture
        .timeline
        .read_stored_page(&main, 0, 1000, head)
        .await
        .unwrap();
    fixture.timeline.close().await.unwrap();
    fixture.db.close().await.unwrap();
    let database = fixture.home.join("dimcode.sqlite");
    rewrite_sqlite_format(&database, 58, false);
    let before = source_hash(&database);
    let (pg, schema, _) = schema_fixture("v58").await;
    assert_eq!(import_postgres(&database, &pg).await.unwrap(), 1);
    assert_eq!(source_hash(&database), before);
    assert_eq!(
        SqliteStorage::open_read_only(database.clone()).unwrap().1,
        58
    );
    let round_trip = PostgresTimelineStore::new(pg.clone());
    let actual = store_records(round_trip.as_ref(), &main, 1..=history.len() as u64)
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(actual).unwrap(),
        serde_json::to_value(history).unwrap()
    );
    let child_branch = round_trip
        .branches("origin")
        .await
        .unwrap()
        .into_iter()
        .find(|branch| branch.info.id == "child")
        .unwrap();
    assert_eq!(child_branch.info.title.as_deref(), Some("first line"));
    round_trip.shutdown().await.unwrap();
    pg.client()
        .await
        .unwrap()
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
    drop(pg);
    fixture.close().await;
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database URI in DIM_TEST_POSTGRES_URL_FILE"]
async fn sqlite_v57_pending_import_completes_the_local_binding() {
    let fixture = Fixture::new().await;
    fixture.session("origin").await;
    let main = TimelineKey {
        session_id: "origin".into(),
        branch_id: "main".into(),
    };
    let child = TimelineKey {
        branch_id: "child".into(),
        ..main.clone()
    };
    publish(
        &fixture.timeline,
        &main,
        vec![
            input_event(),
            untitled_create(1, "child", "first line\nsecond line"),
        ],
    )
    .await;
    publish(&fixture.timeline, &child, vec![input_event()]).await;
    let head = fixture.timeline.head(&main).await.unwrap();
    let history = fixture
        .timeline
        .read_stored_page(&main, 0, 1000, head)
        .await
        .unwrap();
    let child_history = fixture
        .timeline
        .read_stored_page(&child, 0, 1, 1)
        .await
        .unwrap();
    fixture.timeline.close().await.unwrap();
    fixture.db.close().await.unwrap();
    let database = fixture.home.join("dimcode.sqlite");
    rewrite_sqlite_format(&database, 57, false);
    let (pg, schema, _) = schema_fixture("v57pending").await;
    let path = database.canonicalize().unwrap();
    {
        let _lease = lock_database(&path).unwrap();
        assert_eq!(import_locked(&path, &pg).await.unwrap(), 1);
    }
    let marker = fixture.home.join("dimcode.sqlite.session-store");
    let pending = std::fs::read(&marker).unwrap();
    assert_eq!(pending.first(), Some(&b'P'));
    assert_eq!(pending.len(), 17);
    let startup = SqliteStorage::open(database.clone()).err().unwrap();
    assert!(
        startup
            .to_string()
            .contains("pending PostgreSQL Session import")
    );
    let before = source_hash(&database);
    assert_eq!(import_postgres(&database, &pg).await.unwrap(), 1);
    assert_eq!(source_hash(&database), before);
    assert_eq!(std::fs::read(&marker).unwrap().len(), 16);
    assert_eq!(
        SqliteStorage::open_read_only(database.clone()).unwrap().1,
        57
    );
    let client = pg.client().await.unwrap();
    let counts = client
        .query_one(
            "SELECT (SELECT count(*) FROM sqlite_import),
                    (SELECT count(*) FROM agent_sessions),
                    (SELECT count(*) FROM timeline_events)",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(counts.get::<_, i64>(0), 1);
    assert_eq!(counts.get::<_, i64>(1), 1);
    assert_eq!(
        counts.get::<_, i64>(2),
        (history.len() + child_history.len()) as i64
    );
    drop(client);
    pg.client()
        .await
        .unwrap()
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
    drop(pg);
    fixture.close().await;
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database URI in DIM_TEST_POSTGRES_URL_FILE"]
async fn sqlite_other_source_formats_are_rejected_explicitly() {
    let fixture = Fixture::new().await;
    fixture.session("origin").await;
    fixture.timeline.close().await.unwrap();
    fixture.db.close().await.unwrap();
    let database = fixture.home.join("dimcode.sqlite");
    rewrite_sqlite_format(&database, 56, true);
    let before = source_hash(&database);
    let (pg, schema, _) = schema_fixture("v56").await;
    let error = import_postgres(&database, &pg)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("v56"));
    assert!(error.contains("v57"));
    assert!(error.contains(&format!("v{}", crate::storage::STORE_FORMAT)));
    assert_eq!(source_hash(&database), before);
    assert_eq!(
        SqliteStorage::open_read_only(database.clone()).unwrap().1,
        56
    );
    pg.client()
        .await
        .unwrap()
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
    drop(pg);
    fixture.close().await;
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database URI in DIM_TEST_POSTGRES_URL_FILE"]
async fn historical_sqlite_request_import_matches_direct_and_forks_own_their_cut() {
    for format in [57, 58, 61, crate::storage::STORE_FORMAT] {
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
            batch[0].trace.as_mut().unwrap().original.kind = batch[0].event.kind.clone();
            append_requests(fixture.timeline.as_ref(), &key, &batch).await;
            append_requests(direct_store.as_ref(), &key, &batch).await;
        }
        let history = fixture
            .timeline
            .read_stored_page(&key, 0, 8, 8)
            .await
            .unwrap();
        fixture.timeline.close().await.unwrap();
        fixture.db.close().await.unwrap();
        if format < crate::storage::STORE_FORMAT {
            rewrite_sqlite_format(&database, format, false);
        }
        let before = std::fs::read(&database).unwrap();
        let (mut pg, schema, url) = isolated_schema().await;
        for attempt in 0..2 {
            if format == 58 && attempt == 1 {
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
            crate::storage::fork_chain::ForkPoint::Root(4),
            &pg.session_config_text(&key.session_id)
                .await
                .unwrap()
                .unwrap(),
            false,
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
            serde_json::to_vec(
                &dim_agent_runtime::testing::store_records(store.as_ref(), keep, 1..=end)
                    .await
                    .unwrap()
            )
            .unwrap(),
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
