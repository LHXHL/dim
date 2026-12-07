//! Local Docker parity and recovery flow. Supply DIM_TEST_POSTGRES_URL_FILE and run with --ignored.
#[path = "fixtures/postgres_request.rs"]
mod request_fixture;
use dim_agent_runtime::{
    AgentError, QueryComparison, QueryFilter, QueryOperand, QueryOrder, QueryOrderKey, QueryOutput,
    QueryPage, QueryPick, QuerySelect, QuerySpec, SessionConfig, StoredEvent, TimelineKey,
    TimelineQueryDirection, TimelineReadScope, TimelineReadSegment, TimelineStore,
};
use dim_agent_types::{
    AgentEvent, ApprovalCallData, ApprovalDecision, ApprovalRequestData, ApprovalRespondData,
    BranchSource, DeltaData, EventKind, ExtensionEvent, FinishReason, InputConsumedData,
    InputMessageData, InputMode, ModelOutputEndData, ModelOutputOutcome, ModelStartData,
    RecoverySnapshot,
};
use dim_app_server::storage::{
    PostgresStorage, PostgresTimelineStore, SqliteStorage, SqliteTimelineStore,
};
use serde_json::{Value, json};
use std::{num::NonZeroU64, path::PathBuf, sync::Arc};
use uuid::Uuid;

fn event(sequence: u64, end: u64, id: String, delta: &str) -> StoredEvent {
    StoredEvent {
        event: Arc::new(AgentEvent {
            id,
            sequence,
            create_at: sequence,
            tags: Some(vec!["日\0志".into()]),
            parent_call_id: Some("parent".into()),
            kind: EventKind::Text(DeltaData {
                request_id: "request".into(),
                turn_id: "t".into(),
                delta: delta.into(),
            }),
        }),
        batch_end: end,
        trace: None,
    }
}
async fn publish(
    store: &dyn TimelineStore,
    key: &TimelineKey,
    rows: &[StoredEvent],
) -> dim_agent_runtime::Result<()> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    store.append(
        key.clone(),
        rows.to_vec(),
        Box::new(move |r| {
            tx.send(r).unwrap();
        }),
    )?;
    tokio::time::timeout(std::time::Duration::from_secs(20), rx)
        .await
        .unwrap()
        .unwrap()
}
fn eq(path: &str, value: Value) -> QueryFilter {
    QueryFilter::Compare {
        left: QueryOperand::Field { path: path.into() },
        comparison: QueryComparison::Eq,
        right: QueryOperand::Value { value },
    }
}
fn query(filter: Option<QueryFilter>) -> QuerySpec {
    QuerySpec {
        filter,
        select: QuerySelect::Events,
        group_by: vec![],
        pick: None,
        order_by: vec![QueryOrder {
            key: QueryOrderKey::Position,
            direction: TimelineQueryDirection::Descending,
        }],
    }
}
#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn timeline_round_trip_fixed_tail_query_and_reopen_match_sqlite() {
    let url_file = PathBuf::from(
        std::env::var_os("DIM_TEST_POSTGRES_URL_FILE").expect("DIM_TEST_POSTGRES_URL_FILE"),
    );
    let home = tempfile::tempdir().unwrap();
    let postgres = PostgresStorage::open_url_file(&url_file).await.unwrap();
    let store_id = postgres.store_id().to_owned();
    postgres.set_output_root(home.path().to_owned()).unwrap();
    let pg = PostgresTimelineStore::new(postgres.clone());
    let sqlite = SqliteStorage::open(home.path().join("comparison.sqlite")).unwrap();
    let local = SqliteTimelineStore::new(sqlite.clone());
    let key = TimelineKey {
        session_id: Uuid::new_v4().to_string(),
        branch_id: "main".into(),
    };
    let rows = [
        event(1, 2, Uuid::now_v7().to_string(), "alpha"),
        event(2, 2, "event-2".into(), "beta"),
        event(3, 3, "historical-Δ".into(), "needle"),
        event(4, 4, Uuid::new_v4().to_string(), "alpha"),
        event(
            5,
            5,
            Uuid::new_v4().to_string().to_ascii_uppercase(),
            "needle",
        ),
    ];
    let mut scope = TimelineReadScope {
        key: key.clone(),
        through: 5,
        segments: vec![TimelineReadSegment {
            branch_id: "main".into(),
            from: 1,
            through: 5,
            stored_through: 3,
            tail: rows[3..].iter().map(|r| r.event.clone()).collect(),
        }],
    };
    let snapshot = RecoverySnapshot {
        sequence: 1,
        event_id: rows[0].event.id.clone(),
        interpreter: "test".into(),
        state: "old snapshot\0Δ".into(),
    };
    for store in [pg.as_ref() as &dyn TimelineStore, local.as_ref()] {
        store
            .create_session(&key.session_id, &SessionConfig::default())
            .await
            .unwrap();
        publish(store, &key, &rows[..2]).await.unwrap();
        publish(store, &key, &rows[2..3]).await.unwrap();
        assert!(matches!(
            store.batch_end(&key, 1).await,
            Err(AgentError::InvalidInput(_))
        ));
        assert_eq!(store.batch_end_at(&key, 1).await.unwrap(), 2);
        assert_eq!(
            dim_agent_runtime::testing::store_events(store, &key, 1..=2)
                .await
                .unwrap()
                .len(),
            2
        );
        store.save_snapshot(&key, snapshot.clone()).await.unwrap();
    }
    let filter = QueryFilter::And {
        conditions: vec![
            eq("data.request_id", json!("request")),
            eq("data.delta", json!("needle")),
        ],
    };
    let request = query(Some(filter.clone()));
    let mut page = QueryPage {
        limit: NonZeroU64::new(1).unwrap(),
        after: None,
    };
    let expected = local.query(&scope, &request, Some(&page)).await.unwrap();
    let actual = pg.query(&scope, &request, Some(&page)).await.unwrap();
    assert_eq!(json!(actual), json!(expected));
    page.after = actual.next;
    assert!(page.after.is_some());
    for store in [pg.as_ref() as &dyn TimelineStore, local.as_ref()] {
        for row in &rows[3..] {
            publish(store, &key, std::slice::from_ref(row))
                .await
                .unwrap();
        }
    }
    scope.segments[0].stored_through = 5;
    scope.segments[0].tail.clear();
    let next = pg.query(&scope, &request, Some(&page)).await.unwrap();
    assert_eq!(
        json!(next),
        json!(local.query(&scope, &request, Some(&page)).await.unwrap())
    );
    assert!(
        matches!(next.result,QueryOutput::Events{events} if events.len()==1 && events[0].event.sequence==3)
    );
    page.after = None;
    let correlated = QueryFilter::Exists {
        condition: Box::new(QueryFilter::And {
            conditions: vec![
                eq("data.delta", json!("needle")),
                QueryFilter::Compare {
                    left: QueryOperand::Field {
                        path: "data.turn_id".into(),
                    },
                    comparison: QueryComparison::Eq,
                    right: QueryOperand::Outer {
                        path: "data.turn_id".into(),
                    },
                },
            ],
        }),
    };
    let mut grouped = query(Some(filter));
    grouped.group_by = vec!["data.turn_id".into()];
    grouped.pick = Some(QueryPick::Last);
    for spec in [
        query(None),
        query(Some(eq("kind", json!("step/text")))),
        query(Some(correlated)),
        grouped,
        query(Some(eq("id", json!(rows[1].event.id)))),
        query(Some(QueryFilter::Not {
            condition: Box::new(QueryFilter::And {
                conditions: vec![
                    eq("parent_call_id", json!("parent")),
                    eq("data.delta", json!("alpha")),
                ],
            }),
        })),
    ] {
        let pg_result = pg.query(&scope, &spec, Some(&page)).await.unwrap();
        assert_eq!(
            json!(pg_result),
            json!(local.query(&scope, &spec, Some(&page)).await.unwrap())
        );
    }
    pg.shutdown().await.unwrap();
    drop(pg);
    drop(postgres);
    let reopened = PostgresStorage::open_url_file(&url_file).await.unwrap();
    assert_eq!(reopened.store_id(), store_id);
    let pg = PostgresTimelineStore::new(reopened);
    assert_eq!(
        json!(
            dim_agent_runtime::testing::store_records(pg.as_ref(), &key, 1..=5)
                .await
                .unwrap()
        ),
        json!(
            dim_agent_runtime::testing::store_records(local.as_ref(), &key, 1..=5)
                .await
                .unwrap()
        )
    );
    assert_eq!(
        json!(pg.latest_snapshot(&key, 2, "test").await.unwrap().unwrap()),
        json!(snapshot)
    );
    // A repeated batch can be a committed transaction whose reply was lost.
    publish(pg.as_ref(), &key, &rows[..2]).await.unwrap();
    assert_eq!(pg.head(&key).await.unwrap(), 5);
    let other = TimelineKey {
        session_id: Uuid::new_v4().to_string(),
        ..key.clone()
    };
    pg.create_session(&other.session_id, &SessionConfig::default())
        .await
        .unwrap();
    let conflict = [event(5, 5, "conflict".into(), "other")];
    let independent = [event(1, 1, "other-session".into(), "independent")];
    let (rejected, published) = tokio::join!(
        publish(pg.as_ref(), &key, &conflict),
        publish(pg.as_ref(), &other, &independent)
    );
    assert!(rejected.is_err());
    published.unwrap();
    assert_eq!(pg.head(&other).await.unwrap(), 1);
    assert_eq!(pg.head(&key).await.unwrap(), 5);
    assert!(
        publish(
            pg.as_ref(),
            &key,
            &[event(6, 6, "blocked".into(), "not published")]
        )
        .await
        .is_err()
    );
    pg.rollback_session(&other.session_id).await.unwrap();
    pg.release_session(&key.session_id).await.unwrap();
    publish(pg.as_ref(), &key, &[event(6, 6, "resumed".into(), "ok")])
        .await
        .unwrap();
    pg.rollback_session(&key.session_id).await.unwrap();
    assert!(pg.session_config(&key.session_id).await.unwrap().is_none());
    pg.shutdown().await.unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        pg.release_session(&key.session_id),
    )
    .await
    .unwrap()
    .unwrap();
    drop(local);
    sqlite.close().await.unwrap();
}

/// Forward the local, unencrypted test protocol until PostgreSQL acknowledges
/// COMMIT. Dropping that frame makes the real client lose a successful commit.
async fn proxy_connection(
    front: tokio::net::TcpStream,
    backend: (String, u16),
    drop_commit: Arc<std::sync::atomic::AtomicBool>,
) -> std::io::Result<()> {
    use std::sync::atomic::Ordering;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let back = tokio::net::TcpStream::connect(backend).await?;
    let (mut front_read, mut front_write) = front.into_split();
    let (mut back_read, mut back_write) = back.into_split();
    let replies = async move {
        loop {
            let kind = back_read.read_u8().await?;
            let len = back_read.read_u32().await?;
            let mut data =
                vec![0; len.checked_sub(4).ok_or(std::io::ErrorKind::InvalidData)? as usize];
            back_read.read_exact(&mut data).await?;
            if kind == b'C' && data == b"COMMIT\0" && drop_commit.swap(false, Ordering::SeqCst) {
                return Ok::<(), std::io::Error>(());
            }
            front_write.write_u8(kind).await?;
            front_write.write_u32(len).await?;
            front_write.write_all(&data).await?;
        }
    };
    tokio::select! {r=replies=>r,r=tokio::io::copy(&mut front_read,&mut back_write)=>r.map(|_|())}
}

#[tokio::test]
#[ignore = "requires a disposable loopback PostgreSQL database with sslmode=disable"]
async fn writer_recovers_when_postgres_commits_but_the_connection_loses_its_reply() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let url_file =
        std::env::var_os("DIM_TEST_POSTGRES_URL_FILE").expect("DIM_TEST_POSTGRES_URL_FILE");
    let secret = std::fs::read_to_string(url_file).unwrap();
    let mut url = url::Url::parse(secret.trim()).expect("invalid test connection file");
    assert!(
        url.query_pairs()
            .any(|(k, v)| k == "sslmode" && v == "disable")
    );
    let host = url.host_str().unwrap().to_owned();
    assert!(matches!(host.as_str(), "localhost" | "127.0.0.1" | "[::1]"));
    let backend = (host, url.port().unwrap_or(5432));
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    url.set_host(Some("127.0.0.1")).unwrap();
    url.set_port(Some(listener.local_addr().unwrap().port()))
        .unwrap();
    let drop_commit = Arc::new(AtomicBool::new(false));
    let armed = drop_commit.clone();
    let proxy = tokio::spawn(async move {
        while let Ok((front, _)) = listener.accept().await {
            tokio::spawn(proxy_connection(front, backend.clone(), armed.clone()));
        }
    });
    let db = PostgresStorage::open(url.as_str()).await.unwrap();
    let pg = PostgresTimelineStore::new(db);
    let key = TimelineKey {
        session_id: Uuid::new_v4().to_string(),
        branch_id: "main".into(),
    };
    pg.create_session(&key.session_id, &SessionConfig::default())
        .await
        .unwrap();
    let first = request_fixture::pair(0);
    drop_commit.store(true, Ordering::SeqCst);
    publish(pg.as_ref(), &key, &first).await.unwrap();
    assert!(!drop_commit.load(Ordering::SeqCst));
    let second = event(3, 3, Uuid::now_v7().to_string(), "after reconnect");
    publish(pg.as_ref(), &key, std::slice::from_ref(&second))
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_vec(
            &dim_agent_runtime::testing::store_records(pg.as_ref(), &key, 1..=3)
                .await
                .unwrap()
        )
        .unwrap(),
        serde_json::to_vec(&[first[0].clone(), first[1].clone(), second]).unwrap()
    );
    let mut conflict = first.clone();
    conflict[0].trace.as_mut().unwrap().steps.reverse();
    assert!(publish(pg.as_ref(), &key, &conflict).await.is_err());
    pg.rollback_session(&key.session_id).await.unwrap();
    pg.shutdown().await.unwrap();
    proxy.abort();
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn previous_formats_convert_payloads_and_traces_atomically() {
    let url_file = PathBuf::from(
        std::env::var_os("DIM_TEST_POSTGRES_URL_FILE").expect("DIM_TEST_POSTGRES_URL_FILE"),
    );
    let url = std::fs::read_to_string(&url_file)
        .expect("the PostgreSQL URL file")
        .trim()
        .to_owned();
    let (client, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    for version in [1, 2] {
        let schema = format!("upgrade_{}", Uuid::new_v4().simple());
        client
            .batch_execute(&format!("CREATE SCHEMA {schema}; SET search_path={schema}"))
            .await
            .unwrap();
        let mut scoped = url::Url::parse(&url).unwrap();
        scoped
            .query_pairs_mut()
            .append_pair("options", &format!("-csearch_path={schema}"));
        let db = PostgresStorage::open(scoped.as_str()).await.unwrap();
        let id = db.store_id().to_owned();
        let store = PostgresTimelineStore::new(db);
        let key = TimelineKey {
            session_id: "old-session".into(),
            branch_id: "main".into(),
        };
        store
            .create_session(&key.session_id, &SessionConfig::default())
            .await
            .unwrap();
        let batch = request_fixture::pair(0);
        publish(store.as_ref(), &key, &batch).await.unwrap();
        store.shutdown().await.unwrap();
        drop(store);
        request_fixture::legacy_rows(&client, version, &batch).await;
        client
            .batch_execute("UPDATE timeline_payloads SET body='invalid' WHERE sequence=2")
            .await
            .unwrap();
        assert!(PostgresStorage::open(scoped.as_str()).await.is_err());
        let rolled_back = client.query_one("SELECT version,to_regclass('timeline_request_content') IS NULL FROM dim_store_format",&[]).await.unwrap();
        assert_eq!(rolled_back.get::<_, i32>(0), version);
        assert!(rolled_back.get::<_, bool>(1));
        client
            .execute(
                "UPDATE timeline_payloads SET body=$1 WHERE sequence=2",
                &[&serde_json::to_vec(&batch[1].event.kind).unwrap()],
            )
            .await
            .unwrap();
        let reopened = PostgresStorage::open(scoped.as_str()).await.unwrap();
        assert_eq!(reopened.store_id(), id);
        let pg = PostgresTimelineStore::new(reopened);
        assert_eq!(
            serde_json::to_vec(
                &dim_agent_runtime::testing::store_records(pg.as_ref(), &key, 1..=2)
                    .await
                    .unwrap()
            )
            .unwrap(),
            serde_json::to_vec(&batch).unwrap()
        );
        let state = client
            .query_one("SELECT version FROM dim_store_format", &[])
            .await
            .unwrap();
        assert_eq!(state.get::<_, i32>(0), 4);
        pg.shutdown().await.unwrap();
        client
            .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
            .await
            .unwrap();
    }
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn cli_checks_import_target_and_local_binding_before_upgrading_postgres() {
    async fn snapshot(client: &tokio_postgres::Client) -> String {
        client.query_one("SELECT json_build_array(
            (SELECT row_to_json(m) FROM dim_store_format m),
            to_regclass('timeline_request_content') IS NOT NULL,
            EXISTS(SELECT FROM information_schema.columns WHERE table_schema=current_schema() AND table_name='timeline_events' AND column_name='request_refs'),
            (SELECT json_agg(p ORDER BY sequence) FROM timeline_payloads p),
            (SELECT json_agg(e ORDER BY sequence) FROM timeline_events e),
            (SELECT json_agg(r) FROM sqlite_import r))::text", &[]).await.unwrap().get(0)
    }
    let url =
        std::fs::read_to_string(std::env::var_os("DIM_TEST_POSTGRES_URL_FILE").unwrap()).unwrap();
    let (client, connection) = tokio_postgres::connect(url.trim(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let schema = format!("cli_admission_{}", Uuid::new_v4().simple());
    client
        .batch_execute(&format!("CREATE SCHEMA {schema}; SET search_path={schema}"))
        .await
        .unwrap();
    let mut target = url::Url::parse(url.trim()).unwrap();
    target
        .query_pairs_mut()
        .append_pair("options", &format!("-csearch_path={schema}"));
    let home = tempfile::tempdir().unwrap();
    let database = home.path().join("dimcode.sqlite");
    let marker = home.path().join("dimcode.sqlite.session-store");
    let mut url_file = tempfile::NamedTempFile::new_in(home.path()).unwrap();
    std::io::Write::write_all(&mut url_file, target.as_str().as_bytes()).unwrap();
    let run = |args: &[&str]| {
        tokio::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
            .args(args)
            .arg("--database")
            .arg(&database)
            .env("DIM_SESSION_POSTGRES_URL_FILE", url_file.path())
            .env("DIMCODE_HOME", home.path())
            .kill_on_drop(true)
            .output()
    };
    let import = ["--import-postgres"];
    let sqlite = SqliteStorage::open(database.clone()).unwrap();
    let local = SqliteTimelineStore::new(sqlite.clone());
    local
        .create_session("source", &SessionConfig::default())
        .await
        .unwrap();
    let rows = request_fixture::pair(0);
    let key = TimelineKey {
        session_id: "source".into(),
        branch_id: "main".into(),
    };
    publish(local.as_ref(), &key, &rows).await.unwrap();
    local.close().await.unwrap();
    sqlite.close().await.unwrap();
    drop((local, sqlite));
    // The empty target accepts an import. Its resulting receipt also exercises retry on v2.
    assert!(run(&import).await.unwrap().status.success());
    let receipt = client
        .query_one(
            "SELECT source_path,fingerprint,session_count FROM sqlite_import",
            &[],
        )
        .await
        .unwrap();
    let source: Vec<u8> = receipt.get(0);
    let digest: String = receipt.get(1);
    let count: i64 = receipt.get(2);
    let bound = std::fs::read(&marker).unwrap();
    request_fixture::legacy_rows(&client, 2, &rows).await;
    for unrelated_receipt in [false, true] {
        client
            .execute("DELETE FROM sqlite_import", &[])
            .await
            .unwrap();
        if unrelated_receipt {
            client
                .execute(
                    "INSERT INTO sqlite_import VALUES(true,$1,'other',1)",
                    &[&source],
                )
                .await
                .unwrap();
        }
        let before = snapshot(&client).await;
        let refused = run(&import).await.unwrap();
        assert!(!refused.status.success());
        let reason = if unrelated_receipt {
            "different SQLite snapshot"
        } else {
            "empty store"
        };
        assert!(
            String::from_utf8_lossy(&refused.stderr).contains(reason),
            "unexpected import refusal"
        );
        assert_eq!(snapshot(&client).await, before);
        assert_eq!(std::fs::read(&marker).unwrap(), bound);
    }
    let before = snapshot(&client).await;
    let wrong = Uuid::new_v4();
    std::fs::write(&marker, wrong.as_bytes()).unwrap();
    let denied = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        run(&["--mock-model", "--ws", "127.0.0.1:0"]),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!denied.status.success());
    assert!(
        String::from_utf8_lossy(&denied.stderr).contains("originally bound"),
        "unexpected daemon refusal"
    );
    assert_eq!(snapshot(&client).await, before);
    assert_eq!(std::fs::read(&marker).unwrap(), wrong.as_bytes());
    std::fs::write(&marker, &bound).unwrap();
    client
        .execute(
            "UPDATE sqlite_import SET source_path=$1,fingerprint=$2,session_count=$3",
            &[&source, &digest, &count],
        )
        .await
        .unwrap();
    assert!(run(&import).await.unwrap().status.success());
    assert_eq!(
        client
            .query_one("SELECT version FROM dim_store_format", &[])
            .await
            .unwrap()
            .get::<_, i32>(0),
        4
    );
    assert_eq!(std::fs::read(&marker).unwrap(), bound);
    client
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn request_queries_observe_content_only_for_referenced_properties() {
    let config = std::env::var_os("DIM_TEST_POSTGRES_URL_FILE").unwrap();
    let url = std::fs::read_to_string(config).unwrap();
    let (mut observer, connection) = tokio_postgres::connect(url.trim(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let schema = format!("query_{}", Uuid::new_v4().simple());
    observer
        .batch_execute(&format!("CREATE SCHEMA {schema}; SET search_path={schema}"))
        .await
        .unwrap();
    let mut scoped = url::Url::parse(url.trim()).unwrap();
    scoped
        .query_pairs_mut()
        .append_pair("options", &format!("-csearch_path={schema}"));
    let pg = PostgresTimelineStore::new(PostgresStorage::open(scoped.as_str()).await.unwrap());
    let memory = dim_agent_runtime::MemoryTimelineStore::default();
    let home = tempfile::tempdir().unwrap();
    let sqlite = SqliteStorage::open(home.path().join("compare.sqlite")).unwrap();
    let local = SqliteTimelineStore::new(sqlite.clone());
    let key = TimelineKey {
        session_id: "parity".into(),
        branch_id: "main".into(),
    };
    let scope = TimelineReadScope {
        key: key.clone(),
        through: 8,
        segments: vec![TimelineReadSegment {
            branch_id: "main".into(),
            from: 1,
            through: 8,
            stored_through: 8,
            tail: vec![],
        }],
    };
    for store in [&memory as &dyn TimelineStore, local.as_ref(), pg.as_ref()] {
        store
            .create_session(&key.session_id, &SessionConfig::default())
            .await
            .unwrap();
        for i in 0..4 {
            publish(store, &key, &request_fixture::pair(i))
                .await
                .unwrap();
        }
    }
    let field_rows = QuerySelect::Fields {
        fields: vec!["kind".into(), "data.request_id".into()],
    };
    let mut projection = query(Some(eq("kind", json!("model/call"))));
    projection.select = field_rows.clone();
    let mut count = projection.clone();
    count.select = QuerySelect::Count;
    count.order_by.clear();
    let same_request = QueryFilter::Compare {
        left: QueryOperand::Field {
            path: "data.request_id".into(),
        },
        comparison: QueryComparison::Eq,
        right: QueryOperand::Outer {
            path: "data.request_id".into(),
        },
    };
    let mut correlated = count.clone();
    correlated.filter = Some(QueryFilter::Exists {
        condition: Box::new(same_request.clone()),
    });
    // An ACCESS SHARE lock for even a single read would block behind this transaction.
    let lock = observer.transaction().await.unwrap();
    lock.batch_execute("LOCK timeline_request_content IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    let first_page = QueryPage {
        limit: NonZeroU64::new(2).unwrap(),
        after: None,
    };
    for (spec, page) in [
        (&projection, Some(&first_page)),
        (&count, None),
        (&correlated, None),
    ] {
        let actual = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            pg.query(&scope, spec, page),
        )
        .await
        .expect("header-only query read the content table")
        .unwrap();
        assert_eq!(
            json!(actual),
            json!(memory.query(&scope, spec, page).await.unwrap())
        );
        assert_eq!(
            json!(actual),
            json!(local.query(&scope, spec, page).await.unwrap())
        );
    }
    lock.rollback().await.unwrap();
    let mut related = query(Some(QueryFilter::Exists {
        condition: Box::new(QueryFilter::And {
            conditions: vec![
                eq("data.request.messages[0].role", json!("assistant")),
                same_request,
            ],
        }),
    }));
    related.select = field_rows.clone();
    let mut text = query(Some(QueryFilter::TextCandidate {
        field: "data".into(),
        partition_by: vec![],
        terms: vec!["synthetic".into()],
    }));
    text.select = field_rows.clone();
    let mut partition = query(Some(QueryFilter::TextCandidate {
        field: "data.request.system".into(),
        partition_by: vec!["data.request_id".into()],
        terms: vec!["system".into()],
    }));
    partition.select = field_rows.clone();
    let mut partition_key = query(Some(QueryFilter::TextCandidate {
        field: "kind".into(),
        partition_by: vec!["data.request.system".into()],
        terms: vec!["preparemodel".into()],
    }));
    partition_key.select = field_rows;
    let mut messages = projection.clone();
    messages.select = QuerySelect::Fields {
        fields: vec![
            "data.request.messages[].role".into(),
            "data.request.tools".into(),
        ],
    };
    for spec in [
        related,
        text,
        partition,
        partition_key,
        messages,
        query(None),
    ] {
        let mut page = first_page.clone();
        loop {
            let expected = memory.query(&scope, &spec, Some(&page)).await.unwrap();
            let actual = pg.query(&scope, &spec, Some(&page)).await.unwrap();
            assert_eq!(json!(actual), json!(expected));
            assert_eq!(
                json!(local.query(&scope, &spec, Some(&page)).await.unwrap()),
                json!(expected)
            );
            if expected.next.is_none() {
                break;
            }
            page.after = expected.next;
        }
    }
    let expected = request_fixture::pair(3);
    assert_eq!(
        serde_json::to_vec(&pg.trace(&key, 7).await.unwrap()).unwrap(),
        serde_json::to_vec(&expected[0].trace).unwrap()
    );
    // Fail after content insertion and before the second event can commit.
    let before: i64 = observer
        .query_one("SELECT count(*) FROM timeline_request_content", &[])
        .await
        .unwrap()
        .get(0);
    observer
        .batch_execute("ALTER TABLE timeline_events ADD CHECK(sequence <> 10)")
        .await
        .unwrap();
    assert!(
        publish(pg.as_ref(), &key, &request_fixture::pair(4))
            .await
            .is_err()
    );
    let after=observer.query_one("SELECT (SELECT count(*) FROM timeline_request_content),(SELECT count(*) FROM timeline_events)",&[]).await.unwrap();
    assert_eq!(after.get::<_, i64>(0), before);
    assert_eq!(after.get::<_, i64>(1), 8);
    assert_eq!(pg.head(&key).await.unwrap(), 8);
    pg.shutdown().await.unwrap();
    local.close().await.unwrap();
    sqlite.close().await.unwrap();
    observer
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn correlated_and_partitioned_text_queries_match_stores_and_bound_reads() {
    let config = std::env::var_os("DIM_TEST_POSTGRES_URL_FILE").unwrap();
    let url = std::fs::read_to_string(config).unwrap();
    let (mut observer, connection) = tokio_postgres::connect(url.trim(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let schema = format!("pushdown_{}", Uuid::new_v4().simple());
    observer
        .batch_execute(&format!("CREATE SCHEMA {schema}; SET search_path={schema}"))
        .await
        .unwrap();
    let mut scoped = url::Url::parse(url.trim()).unwrap();
    scoped
        .query_pairs_mut()
        .append_pair("options", &format!("-csearch_path={schema}"));
    let pg = PostgresTimelineStore::new(PostgresStorage::open(scoped.as_str()).await.unwrap());
    let memory = dim_agent_runtime::MemoryTimelineStore::default();
    let home = tempfile::tempdir().unwrap();
    let sqlite = SqliteStorage::open(home.path().join("compare.sqlite")).unwrap();
    let local = SqliteTimelineStore::new(sqlite.clone());
    let key = TimelineKey {
        session_id: "pushdown".into(),
        branch_id: "main".into(),
    };

    let make =
        |sequence: u64, id: String, parent_call_id: Option<&str>, kind: EventKind| StoredEvent {
            event: Arc::new(AgentEvent {
                id,
                sequence,
                create_at: sequence,
                tags: None,
                parent_call_id: parent_call_id.map(str::to_owned),
                kind,
            }),
            batch_end: sequence,
            trace: None,
        };
    let shift = |mut rows: Vec<StoredEvent>, offset: u64| {
        for row in &mut rows {
            let event = Arc::make_mut(&mut row.event);
            event.sequence += offset;
            event.create_at += offset;
            row.batch_end += offset;
        }
        rows
    };

    let input_open_id = Uuid::now_v7().to_string();
    let input_consumed_id = Uuid::now_v7().to_string();
    let input_unmatched_id = Uuid::now_v7().to_string();
    let req0 = shift(request_fixture::pair(0).to_vec(), 6);
    let req1 = shift(request_fixture::pair(1).to_vec(), 6);
    let (turn1, req1_id) = match &req1[1].event.kind {
        EventKind::ModelCall(data) => (data.turn_id.clone(), data.request_id.clone()),
        _ => unreachable!(),
    };
    let approval_request = |seq: u64, approval_id: &str, op_id: &str| {
        make(
            seq,
            Uuid::now_v7().to_string(),
            None,
            EventKind::ApprovalRequest(ApprovalRequestData {
                approval_id: approval_id.into(),
                source: BranchSource::Host {
                    operation_id: op_id.into(),
                },
                call: ApprovalCallData {
                    name: "bash".into(),
                    input: Default::default(),
                },
                reason: "confirm".into(),
            }),
        )
    };
    let mut batches: Vec<Vec<StoredEvent>> = vec![
        vec![StoredEvent {
            event: Arc::new(AgentEvent {
                id: input_open_id.clone(),
                sequence: 1,
                create_at: 1,
                tags: Some(vec!["tag-1".into(), "日\0志".into()]),
                parent_call_id: None,
                kind: EventKind::InputMessage(InputMessageData::text(
                    "alpha-queue",
                    Some(InputMode::Queue),
                )),
            }),
            batch_end: 1,
            trace: None,
        }],
        vec![make(
            2,
            input_consumed_id.clone(),
            None,
            EventKind::InputMessage(InputMessageData::text(
                "unicode-\u{212A}elvin-match",
                Some(InputMode::Steer),
            )),
        )],
        vec![make(
            3,
            Uuid::now_v7().to_string(),
            None,
            EventKind::InputConsumed(InputConsumedData {
                input_id: input_consumed_id.clone(),
            }),
        )],
        vec![make(
            4,
            input_unmatched_id.clone(),
            None,
            EventKind::InputMessage(InputMessageData::text(
                "beta-unmatched",
                Some(InputMode::Steer),
            )),
        )],
        vec![make(
            5,
            Uuid::now_v7().to_string(),
            None,
            EventKind::InputConsumed(InputConsumedData {
                input_id: input_unmatched_id.clone(),
            }),
        )],
        vec![make(
            6,
            "non-uuid-child-input".into(),
            Some("parent-call"),
            EventKind::InputMessage(InputMessageData::text(
                "child-queue",
                Some(InputMode::Queue),
            )),
        )],
        req0,
        req1,
        vec![make(
            11,
            Uuid::now_v7().to_string(),
            None,
            EventKind::ModelStart(ModelStartData {
                turn_id: turn1.clone(),
                request_id: req1_id.clone(),
            }),
        )],
        vec![make(
            12,
            Uuid::now_v7().to_string(),
            None,
            EventKind::Text(DeltaData {
                turn_id: turn1.clone(),
                request_id: req1_id.clone(),
                delta: "cross-delta-syn".into(),
            }),
        )],
        vec![make(
            13,
            Uuid::now_v7().to_string(),
            None,
            EventKind::Text(DeltaData {
                turn_id: turn1.clone(),
                request_id: req1_id.clone(),
                delta: "thetic-boundary".into(),
            }),
        )],
        vec![make(
            14,
            Uuid::now_v7().to_string(),
            None,
            EventKind::ModelOutputEnd(ModelOutputEndData {
                turn_id: turn1.clone(),
                request_id: req1_id.clone(),
                outcome: ModelOutputOutcome::Completed {
                    finish_reason: FinishReason::EndTurn,
                },
            }),
        )],
        vec![make(
            15,
            Uuid::now_v7().to_string(),
            None,
            EventKind::Text(DeltaData {
                turn_id: "turn-other".into(),
                request_id: "request-other".into(),
                delta: "synthetic-other-request".into(),
            }),
        )],
        vec![approval_request(16, "ap-open-1", "op-1")],
        vec![approval_request(17, "ap-open-2", "op-2")],
        vec![approval_request(18, "ap-open-3", "op-3")],
        vec![approval_request(19, "ap-done", "op-4")],
        vec![make(
            20,
            Uuid::now_v7().to_string(),
            None,
            EventKind::ApprovalRespond(ApprovalRespondData {
                approval_id: "ap-done".into(),
                decision: ApprovalDecision::Allow,
            }),
        )],
        vec![make(
            21,
            Uuid::now_v7().to_string(),
            None,
            EventKind::Extension(
                ExtensionEvent::new("custom", "start", json!({"task_id": 42})).unwrap(),
            ),
        )],
        vec![make(
            22,
            Uuid::now_v7().to_string(),
            None,
            EventKind::Extension(
                ExtensionEvent::new("custom", "end", json!({"task_id": 42})).unwrap(),
            ),
        )],
    ];
    let all_rows: Vec<StoredEvent> = batches.iter().flatten().cloned().collect();
    let total = all_rows.len() as u64;
    for store in [&memory as &dyn TimelineStore, local.as_ref(), pg.as_ref()] {
        store
            .create_session(&key.session_id, &SessionConfig::default())
            .await
            .unwrap();
        for batch in &batches {
            publish(store, &key, batch).await.unwrap();
        }
    }
    batches.clear();

    let eq_outer = |inner: &str, outer: &str| QueryFilter::Compare {
        left: QueryOperand::Field { path: inner.into() },
        comparison: QueryComparison::Eq,
        right: QueryOperand::Outer { path: outer.into() },
    };
    let top_level = QueryFilter::Not {
        condition: Box::new(QueryFilter::Present {
            value: QueryOperand::Field {
                path: "parent_call_id".into(),
            },
        }),
    };
    let open_model_call = QueryFilter::And {
        conditions: vec![
            eq("kind", json!("model/call")),
            top_level.clone(),
            QueryFilter::Not {
                condition: Box::new(QueryFilter::Exists {
                    condition: Box::new(QueryFilter::And {
                        conditions: vec![
                            eq("kind", json!("step/model-output-end")),
                            eq_outer("data.turn_id", "data.turn_id"),
                            eq_outer("data.request_id", "data.request_id"),
                        ],
                    }),
                }),
            },
        ],
    };
    let open_approval = QueryFilter::And {
        conditions: vec![
            eq("kind", json!("approval/request")),
            QueryFilter::Not {
                condition: Box::new(QueryFilter::Exists {
                    condition: Box::new(QueryFilter::And {
                        conditions: vec![
                            eq("kind", json!("approval/respond")),
                            eq_outer("data.approval_id", "data.approval_id"),
                        ],
                    }),
                }),
            },
        ],
    };
    let open_top_level_input = QueryFilter::And {
        conditions: vec![
            eq("kind", json!("input/message")),
            top_level.clone(),
            QueryFilter::Not {
                condition: Box::new(QueryFilter::Exists {
                    condition: Box::new(QueryFilter::And {
                        conditions: vec![
                            QueryFilter::In {
                                value: QueryOperand::Field {
                                    path: "kind".into(),
                                },
                                values: vec![json!("input/consumed"), json!("input/deleted")],
                            },
                            eq_outer("data.input_id", "id"),
                        ],
                    }),
                }),
            },
        ],
    };
    let consumed_with_origin = QueryFilter::And {
        conditions: vec![
            eq("kind", json!("input/consumed")),
            QueryFilter::Exists {
                condition: Box::new(QueryFilter::And {
                    conditions: vec![
                        eq("kind", json!("input/message")),
                        eq_outer("id", "data.input_id"),
                    ],
                }),
            },
        ],
    };
    let has_parent = QueryFilter::Present {
        value: QueryOperand::Field {
            path: "parent_call_id".into(),
        },
    };
    let core_seq_and_context_eq = QueryFilter::And {
        conditions: vec![
            eq("kind", json!("input/message")),
            QueryFilter::Exists {
                condition: Box::new(QueryFilter::And {
                    conditions: vec![
                        eq("kind", json!("input/message")),
                        eq_outer("position.sequence", "position.sequence"),
                        eq_outer("context.render", "context.render"),
                    ],
                }),
            },
        ],
    };
    let full_scope = TimelineReadScope {
        key: key.clone(),
        through: total,
        segments: vec![TimelineReadSegment {
            branch_id: "main".into(),
            from: 1,
            through: total,
            stored_through: total,
            tail: vec![],
        }],
    };
    let split_scope = TimelineReadScope {
        key: key.clone(),
        through: total,
        segments: vec![
            TimelineReadSegment {
                branch_id: "main".into(),
                from: 1,
                through: 10,
                stored_through: 10,
                tail: vec![],
            },
            TimelineReadSegment {
                branch_id: "main".into(),
                from: 11,
                through: total,
                stored_through: total,
                tail: vec![],
            },
        ],
    };

    let lock = observer.transaction().await.unwrap();
    lock.batch_execute("LOCK timeline_payloads, timeline_request_content IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    for filter in [
        &open_model_call,
        &open_approval,
        &open_top_level_input,
        &consumed_with_origin,
        &has_parent,
        &core_seq_and_context_eq,
    ] {
        for select in [QuerySelect::Exists, QuerySelect::Count] {
            let spec = QuerySpec {
                filter: Some(filter.clone()),
                select,
                group_by: vec![],
                pick: None,
                order_by: vec![],
            };
            let actual = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                pg.query(&full_scope, &spec, None),
            )
            .await
            .expect("header-only correlated query read payloads or request content")
            .unwrap();
            let expected = memory.query(&full_scope, &spec, None).await.unwrap();
            assert_eq!(json!(actual), json!(expected));
            assert_eq!(
                json!(local.query(&full_scope, &spec, None).await.unwrap()),
                json!(expected)
            );
        }
    }
    let all_envelope_fields = QuerySelect::Fields {
        fields: vec![
            "id".into(),
            "kind".into(),
            "position".into(),
            "position.branch_id".into(),
            "position.sequence".into(),
            "create_at".into(),
            "parent_call_id".into(),
            "tags".into(),
        ],
    };
    let approval_header_fields = QuerySelect::Fields {
        fields: vec![
            "id".into(),
            "data.approval_id".into(),
            "data.source.operation_id".into(),
            "data.request_id".into(),
        ],
    };
    let consumed_header_fields = QuerySelect::Fields {
        fields: vec!["id".into(), "data.input_id".into()],
    };
    for (scope_ref, spec, page_size) in [
        (
            &full_scope,
            QuerySpec {
                filter: None,
                select: all_envelope_fields.clone(),
                group_by: vec![],
                pick: None,
                order_by: vec![],
            },
            3,
        ),
        (
            &split_scope,
            QuerySpec {
                filter: None,
                select: all_envelope_fields.clone(),
                group_by: vec![],
                pick: None,
                order_by: vec![QueryOrder {
                    key: QueryOrderKey::Position,
                    direction: TimelineQueryDirection::Ascending,
                }],
            },
            4,
        ),
        (
            &split_scope,
            QuerySpec {
                filter: None,
                select: all_envelope_fields,
                group_by: vec![],
                pick: None,
                order_by: vec![QueryOrder {
                    key: QueryOrderKey::Position,
                    direction: TimelineQueryDirection::Descending,
                }],
            },
            4,
        ),
        (
            &full_scope,
            QuerySpec {
                filter: Some(open_approval.clone()),
                select: approval_header_fields,
                group_by: vec![],
                pick: None,
                order_by: vec![],
            },
            1,
        ),
        (
            &split_scope,
            QuerySpec {
                filter: Some(consumed_with_origin.clone()),
                select: consumed_header_fields.clone(),
                group_by: vec![],
                pick: Some(QueryPick::First),
                order_by: vec![],
            },
            1,
        ),
        (
            &split_scope,
            QuerySpec {
                filter: Some(consumed_with_origin.clone()),
                select: consumed_header_fields,
                group_by: vec![],
                pick: Some(QueryPick::Last),
                order_by: vec![],
            },
            1,
        ),
        (
            &split_scope,
            QuerySpec {
                filter: None,
                select: QuerySelect::Fields {
                    fields: vec!["id".into(), "position.sequence".into()],
                },
                group_by: vec![],
                pick: Some(QueryPick::First),
                order_by: vec![],
            },
            1,
        ),
        (
            &split_scope,
            QuerySpec {
                filter: None,
                select: QuerySelect::Fields {
                    fields: vec!["id".into(), "position.sequence".into()],
                },
                group_by: vec![],
                pick: Some(QueryPick::Last),
                order_by: vec![],
            },
            1,
        ),
        (
            &full_scope,
            QuerySpec {
                filter: Some(has_parent),
                select: QuerySelect::Fields {
                    fields: vec!["id".into(), "parent_call_id".into()],
                },
                group_by: vec![],
                pick: None,
                order_by: vec![],
            },
            2,
        ),
    ] {
        let mut page = QueryPage {
            limit: NonZeroU64::new(page_size).unwrap(),
            after: None,
        };
        let mut collected = 0usize;
        loop {
            let expected = memory.query(scope_ref, &spec, Some(&page)).await.unwrap();
            let actual = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                pg.query(scope_ref, &spec, Some(&page)),
            )
            .await
            .expect("header-only Fields query read payloads or request content")
            .unwrap();
            assert_eq!(json!(actual), json!(expected));
            assert_eq!(
                json!(local.query(scope_ref, &spec, Some(&page)).await.unwrap()),
                json!(expected)
            );
            if let QueryOutput::Rows { rows } = &actual.result {
                collected += rows.len();
            }
            if expected.next.is_none() {
                break;
            }
            page.after = expected.next;
        }
        assert!(collected >= 1, "expected header rows for {spec:?}");
    }
    let mut repeated_fields = vec!["id".into(); 832];
    repeated_fields.push("kind".into());
    let repeated_id_spec = QuerySpec {
        filter: None,
        select: QuerySelect::Fields {
            fields: repeated_fields,
        },
        group_by: vec![],
        pick: None,
        order_by: vec![],
    };
    let repeated_id_page = QueryPage {
        limit: NonZeroU64::new(1).unwrap(),
        after: None,
    };
    let repeated_expected = memory
        .query(&full_scope, &repeated_id_spec, Some(&repeated_id_page))
        .await
        .unwrap();
    let repeated_actual = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        pg.query(&full_scope, &repeated_id_spec, Some(&repeated_id_page)),
    )
    .await
    .expect("repeated header Fields query read payloads or request content")
    .unwrap();
    assert_eq!(json!(repeated_actual), json!(repeated_expected));
    assert_eq!(
        json!(
            local
                .query(&full_scope, &repeated_id_spec, Some(&repeated_id_page))
                .await
                .unwrap()
        ),
        json!(repeated_expected)
    );
    lock.rollback().await.unwrap();

    let ext_numeric_field_spec = QuerySpec {
        filter: Some(eq("kind", json!("custom/start"))),
        select: QuerySelect::Fields {
            fields: vec!["id".into(), "data.task_id".into()],
        },
        group_by: vec![],
        pick: None,
        order_by: vec![],
    };
    let ext_field_page = QueryPage {
        limit: NonZeroU64::new(5).unwrap(),
        after: None,
    };
    let ext_field_expected = memory
        .query(&full_scope, &ext_numeric_field_spec, Some(&ext_field_page))
        .await
        .unwrap();
    let ext_field_actual = pg
        .query(&full_scope, &ext_numeric_field_spec, Some(&ext_field_page))
        .await
        .unwrap();
    assert_eq!(json!(ext_field_actual), json!(ext_field_expected));
    assert_eq!(
        json!(
            local
                .query(&full_scope, &ext_numeric_field_spec, Some(&ext_field_page))
                .await
                .unwrap()
        ),
        json!(ext_field_expected)
    );
    let bad_cursor_spec = QuerySpec {
        filter: Some(open_approval.clone()),
        select: QuerySelect::Fields {
            fields: vec!["id".into()],
        },
        group_by: vec![],
        pick: None,
        order_by: vec![],
    };
    let bad_cursor_page = QueryPage {
        limit: NonZeroU64::new(1).unwrap(),
        after: Some(dim_agent_runtime::QueryCursor {
            binding: full_scope.query_binding(&bad_cursor_spec).unwrap(),
            keys: vec![dim_agent_runtime::QueryValue::Value { value: json!(0) }],
        }),
    };
    assert!(matches!(
        pg.query(&full_scope, &bad_cursor_spec, Some(&bad_cursor_page))
            .await,
        Err(AgentError::InvalidInput(_))
    ));

    let mixed_queue_inputs = QueryFilter::And {
        conditions: vec![
            eq("kind", json!("input/message")),
            top_level,
            eq("data.mode", json!("queue")),
            QueryFilter::Not {
                condition: Box::new(QueryFilter::Exists {
                    condition: Box::new(QueryFilter::And {
                        conditions: vec![
                            QueryFilter::In {
                                value: QueryOperand::Field {
                                    path: "kind".into(),
                                },
                                values: vec![json!("input/consumed"), json!("input/deleted")],
                            },
                            eq_outer("data.input_id", "id"),
                        ],
                    }),
                }),
            },
        ],
    };
    let recall_cross_delta = QueryFilter::Or {
        conditions: vec![
            QueryFilter::And {
                conditions: vec![
                    eq("kind", json!("input/consumed")),
                    QueryFilter::Exists {
                        condition: Box::new(QueryFilter::And {
                            conditions: vec![
                                eq("kind", json!("input/message")),
                                eq_outer("id", "data.input_id"),
                                QueryFilter::TextCandidate {
                                    field: "data".into(),
                                    partition_by: vec![],
                                    terms: vec!["kelvin".into()],
                                },
                            ],
                        }),
                    },
                ],
            },
            QueryFilter::And {
                conditions: vec![
                    eq("kind", json!("step/model-start")),
                    QueryFilter::Exists {
                        condition: Box::new(QueryFilter::And {
                            conditions: vec![
                                eq("kind", json!("step/text")),
                                eq_outer("data.request_id", "data.request_id"),
                                QueryFilter::TextCandidate {
                                    field: "data.delta".into(),
                                    partition_by: vec!["kind".into(), "data.request_id".into()],
                                    terms: vec!["synthetic".into()],
                                },
                            ],
                        }),
                    },
                ],
            },
        ],
    };
    let scoped_partition_text = QueryFilter::And {
        conditions: vec![
            eq("data.request_id", json!(req1_id)),
            QueryFilter::TextCandidate {
                field: "data.delta".into(),
                partition_by: vec!["kind".into(), "data.request_id".into()],
                terms: vec!["synthetic".into()],
            },
        ],
    };
    let numeric_extension = QueryFilter::And {
        conditions: vec![
            eq("kind", json!("custom/start")),
            QueryFilter::Exists {
                condition: Box::new(QueryFilter::And {
                    conditions: vec![
                        eq("kind", json!("custom/end")),
                        eq_outer("data.task_id", "data.task_id"),
                    ],
                }),
            },
        ],
    };
    let nested_root_exists = QueryFilter::And {
        conditions: vec![
            eq("kind", json!("input/consumed")),
            QueryFilter::Exists {
                condition: Box::new(QueryFilter::And {
                    conditions: vec![
                        eq("kind", json!("approval/request")),
                        QueryFilter::Exists {
                            condition: Box::new(QueryFilter::And {
                                conditions: vec![
                                    eq("kind", json!("input/message")),
                                    QueryFilter::Compare {
                                        left: QueryOperand::Field { path: "id".into() },
                                        comparison: QueryComparison::Eq,
                                        right: QueryOperand::Root {
                                            path: "data.input_id".into(),
                                        },
                                    },
                                ],
                            }),
                        },
                    ],
                }),
            },
        ],
    };
    let nested_root_not_exists = QueryFilter::And {
        conditions: vec![
            eq("kind", json!("approval/respond")),
            QueryFilter::Not {
                condition: Box::new(QueryFilter::Exists {
                    condition: Box::new(QueryFilter::And {
                        conditions: vec![
                            eq("kind", json!("approval/request")),
                            QueryFilter::Compare {
                                left: QueryOperand::Field {
                                    path: "position.sequence".into(),
                                },
                                comparison: QueryComparison::Le,
                                right: QueryOperand::Outer {
                                    path: "position.sequence".into(),
                                },
                            },
                            QueryFilter::Not {
                                condition: Box::new(QueryFilter::Exists {
                                    condition: Box::new(QueryFilter::And {
                                        conditions: vec![
                                            eq("kind", json!("approval/request")),
                                            QueryFilter::Compare {
                                                left: QueryOperand::Field {
                                                    path: "position.sequence".into(),
                                                },
                                                comparison: QueryComparison::Gt,
                                                right: QueryOperand::Outer {
                                                    path: "position.sequence".into(),
                                                },
                                            },
                                            QueryFilter::Compare {
                                                left: QueryOperand::Field {
                                                    path: "position.sequence".into(),
                                                },
                                                comparison: QueryComparison::Le,
                                                right: QueryOperand::Root {
                                                    path: "position.sequence".into(),
                                                },
                                            },
                                        ],
                                    }),
                                }),
                            },
                        ],
                    }),
                }),
            },
        ],
    };

    let id_fields = QuerySelect::Fields {
        fields: vec!["id".into(), "position.sequence".into()],
    };
    let mut positive_pick = QuerySpec {
        filter: Some(consumed_with_origin.clone()),
        select: id_fields.clone(),
        group_by: vec![],
        pick: Some(QueryPick::Last),
        order_by: vec![],
    };
    let lock = observer.transaction().await.unwrap();
    lock.batch_execute("LOCK timeline_request_content IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    for filter in [&nested_root_exists, &nested_root_not_exists] {
        for select in [QuerySelect::Exists, QuerySelect::Count] {
            let spec = QuerySpec {
                filter: Some(filter.clone()),
                select,
                group_by: vec![],
                pick: None,
                order_by: vec![],
            };
            let expected = memory.query(&full_scope, &spec, None).await.unwrap();
            let actual = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                pg.query(&full_scope, &spec, None),
            )
            .await
            .expect("nested Root query unexpectedly read timeline_request_content")
            .unwrap();
            assert_eq!(json!(actual), json!(expected));
            assert_eq!(
                json!(local.query(&full_scope, &spec, None).await.unwrap()),
                json!(expected)
            );
        }
    }
    let nested_root_count = pg
        .query(
            &full_scope,
            &QuerySpec {
                filter: Some(nested_root_exists.clone()),
                select: QuerySelect::Count,
                group_by: vec![],
                pick: None,
                order_by: vec![],
            },
            None,
        )
        .await
        .unwrap();
    assert!(matches!(
        nested_root_count.result,
        QueryOutput::Count { count: 2 }
    ));
    for spec in [
        QuerySpec {
            filter: Some(open_approval.clone()),
            select: id_fields.clone(),
            group_by: vec![],
            pick: None,
            order_by: vec![],
        },
        QuerySpec {
            filter: Some(consumed_with_origin.clone()),
            select: id_fields.clone(),
            group_by: vec![],
            pick: None,
            order_by: vec![],
        },
        positive_pick.clone(),
        QuerySpec {
            filter: Some(mixed_queue_inputs.clone()),
            select: id_fields.clone(),
            group_by: vec![],
            pick: None,
            order_by: vec![],
        },
        QuerySpec {
            filter: Some(recall_cross_delta.clone()),
            select: id_fields.clone(),
            group_by: vec![],
            pick: None,
            order_by: vec![],
        },
        QuerySpec {
            filter: Some(scoped_partition_text),
            select: id_fields.clone(),
            group_by: vec![],
            pick: None,
            order_by: vec![],
        },
        QuerySpec {
            filter: Some(numeric_extension),
            select: id_fields.clone(),
            group_by: vec![],
            pick: None,
            order_by: vec![],
        },
        QuerySpec {
            filter: Some(nested_root_exists),
            select: id_fields.clone(),
            group_by: vec![],
            pick: None,
            order_by: vec![],
        },
    ] {
        let mut page = QueryPage {
            limit: NonZeroU64::new(1).unwrap(),
            after: None,
        };
        let mut collected = 0usize;
        loop {
            let expected = memory.query(&full_scope, &spec, Some(&page)).await.unwrap();
            let actual = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                pg.query(&full_scope, &spec, Some(&page)),
            )
            .await
            .expect("query unexpectedly read timeline_request_content")
            .unwrap();
            assert_eq!(json!(actual), json!(expected));
            assert_eq!(
                json!(local.query(&full_scope, &spec, Some(&page)).await.unwrap()),
                json!(expected)
            );
            if let QueryOutput::Rows { rows } = &actual.result {
                collected += rows.len();
            }
            if expected.next.is_none() {
                break;
            }
            page.after = expected.next;
        }
        assert!(collected >= 1, "expected at least one row for {spec:?}");
    }
    positive_pick.select = QuerySelect::Events;
    let pick_actual = pg
        .query(
            &full_scope,
            &positive_pick,
            Some(&QueryPage {
                limit: NonZeroU64::MIN,
                after: None,
            }),
        )
        .await
        .unwrap();
    let pick_expected = memory
        .query(
            &full_scope,
            &positive_pick,
            Some(&QueryPage {
                limit: NonZeroU64::MIN,
                after: None,
            }),
        )
        .await
        .unwrap();
    assert_eq!(json!(pick_actual), json!(pick_expected));
    assert!(matches!(
        pick_actual.result,
        QueryOutput::Events { ref events } if events.len() == 1 && events[0].event.sequence == 5
    ));
    lock.rollback().await.unwrap();

    let tail_scope = TimelineReadScope {
        key: key.clone(),
        through: 14,
        segments: vec![TimelineReadSegment {
            branch_id: "main".into(),
            from: 1,
            through: 14,
            stored_through: 12,
            tail: vec![all_rows[12].event.clone(), all_rows[13].event.clone()],
        }],
    };
    for (spec, page) in [
        (
            QuerySpec {
                filter: Some(open_model_call),
                select: QuerySelect::Count,
                group_by: vec![],
                pick: None,
                order_by: vec![],
            },
            None,
        ),
        (
            QuerySpec {
                filter: Some(recall_cross_delta.clone()),
                select: id_fields.clone(),
                group_by: vec![],
                pick: None,
                order_by: vec![],
            },
            Some(QueryPage {
                limit: NonZeroU64::new(10).unwrap(),
                after: None,
            }),
        ),
    ] {
        let expected = memory
            .query(&tail_scope, &spec, page.as_ref())
            .await
            .unwrap();
        let actual = pg.query(&tail_scope, &spec, page.as_ref()).await.unwrap();
        assert_eq!(json!(actual), json!(expected));
        assert_eq!(
            json!(
                local
                    .query(&tail_scope, &spec, page.as_ref())
                    .await
                    .unwrap()
            ),
            json!(expected)
        );
    }

    let backup_body =
        |seq: i64| serde_json::to_vec(&all_rows[(seq - 1) as usize].event.kind).unwrap();
    observer
        .batch_execute("UPDATE timeline_payloads SET body='invalid' WHERE sequence NOT IN (16, 17)")
        .await
        .unwrap();
    let approval_page1 = pg
        .query(
            &full_scope,
            &QuerySpec {
                filter: Some(open_approval),
                select: QuerySelect::Fields {
                    fields: vec!["id".into(), "data.reason".into()],
                },
                group_by: vec![],
                pick: None,
                order_by: vec![],
            },
            Some(&QueryPage {
                limit: NonZeroU64::new(1).unwrap(),
                after: None,
            }),
        )
        .await
        .expect("correlated exact page 1 read excluded or page-3 payloads");
    assert!(matches!(
        approval_page1.result,
        QueryOutput::Rows { ref rows }
            if rows.len() == 1
                && rows[0].values[1]
                    == dim_agent_runtime::QueryValue::Value {
                        value: json!("confirm"),
                    }
    ));
    assert!(approval_page1.next.is_some());

    observer
        .execute(
            "UPDATE timeline_payloads SET body=$1 WHERE sequence=1",
            &[&backup_body(1)],
        )
        .await
        .unwrap();
    observer
        .batch_execute("UPDATE timeline_payloads SET body='invalid' WHERE sequence <> 1")
        .await
        .unwrap();
    let queue_actual = pg
        .query(
            &full_scope,
            &QuerySpec {
                filter: Some(mixed_queue_inputs),
                select: id_fields.clone(),
                group_by: vec![],
                pick: None,
                order_by: vec![],
            },
            Some(&QueryPage {
                limit: NonZeroU64::new(10).unwrap(),
                after: None,
            }),
        )
        .await
        .expect("mixed And anti-join read excluded or inner payloads");
    assert!(matches!(
        queue_actual.result,
        QueryOutput::Rows { ref rows } if rows.len() == 1
    ));

    for seq in [2_i64, 3, 11, 12, 13, 15] {
        observer
            .execute(
                "UPDATE timeline_payloads SET body=$1 WHERE sequence=$2",
                &[&backup_body(seq), &seq],
            )
            .await
            .unwrap();
    }
    observer
        .batch_execute(
            "UPDATE timeline_payloads SET body='invalid' WHERE sequence NOT IN (2, 3, 11, 12, 13, 15)",
        )
        .await
        .unwrap();
    let recall_spec = QuerySpec {
        filter: Some(recall_cross_delta),
        select: id_fields,
        group_by: vec![],
        pick: None,
        order_by: vec![],
    };
    let recall_page = QueryPage {
        limit: NonZeroU64::new(10).unwrap(),
        after: None,
    };
    let recall_actual = pg
        .query(&full_scope, &recall_spec, Some(&recall_page))
        .await
        .expect("Recall query read unrelated or non-matching payloads");
    let recall_expected = memory
        .query(&full_scope, &recall_spec, Some(&recall_page))
        .await
        .unwrap();
    assert_eq!(json!(recall_actual), json!(recall_expected));

    pg.shutdown().await.unwrap();
    local.close().await.unwrap();
    sqlite.close().await.unwrap();
    observer
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
}
