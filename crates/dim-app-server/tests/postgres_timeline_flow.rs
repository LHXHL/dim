use crate::approval_sources;
#[path = "fixtures/postgres_request.rs"]
mod request_fixture;
use dim_agent_runtime::{
    AgentError, QueryComparison, QueryFilter, QueryOperand, QueryOrder, QueryOrderKey, QueryOutput,
    QueryPage, QueryPick, QuerySelect, QuerySpec, SessionConfig, StoredEvent, TimelineKey,
    TimelineQueryDirection, TimelineReadScope, TimelineReadSegment, TimelineStore,
};
use dim_agent_types::{
    AgentEvent, ApprovalCallData, ApprovalDecision, ApprovalRequestData, ApprovalRespondData,
    ApprovalSource, BranchDefaultData, BranchSource, DeltaData, EventKind, ExtensionEvent,
    FinishReason, InputConsumedData, InputMessageData, InputMode, ModelOutputEndData,
    ModelOutputOutcome, ModelStartData, RecoverySnapshot, SessionForkedData,
};
use dim_app_server::storage::{
    PostgresStorage, PostgresTimelineStore, SqliteStorage, SqliteTimelineStore,
    THREAD_TARGET_DEFAULT_SQL,
};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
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
fn query_ascending(filter: Option<QueryFilter>) -> QuerySpec {
    QuerySpec {
        filter,
        select: QuerySelect::Events,
        group_by: vec![],
        pick: None,
        order_by: vec![QueryOrder {
            key: QueryOrderKey::Position,
            direction: TimelineQueryDirection::Ascending,
        }],
    }
}
fn page(limit: u64) -> QueryPage {
    QueryPage {
        limit: NonZeroU64::new(limit).unwrap(),
        after: None,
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
        StoredEvent {
            event: Arc::new(AgentEvent {
                id: Uuid::now_v7().to_string(),
                sequence: 1,
                create_at: 1,
                tags: Some(vec!["日\0志".into()]),
                parent_call_id: Some("parent".into()),
                kind: EventKind::ModelStart(ModelStartData {
                    request_id: "request".into(),
                    turn_id: "t".into(),
                }),
            }),
            batch_end: 2,
            trace: None,
        },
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
    assert_eq!(
        json!(
            local
                .latest_snapshot(&key, 2, "test")
                .await
                .unwrap()
                .unwrap()
        ),
        json!(snapshot)
    );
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

#[derive(Default)]
struct Traffic {
    statements: AtomicUsize,
    bytes: AtomicUsize,
}

async fn proxy_connection(
    front: tokio::net::TcpStream,
    backend: (String, u16),
    drop_commit: Arc<AtomicBool>,
    traffic: Arc<Traffic>,
) -> std::io::Result<()> {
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
            traffic.bytes.fetch_add(len as usize + 1, Ordering::Relaxed);
            if kind == b'C' {
                traffic.statements.fetch_add(1, Ordering::Relaxed);
            }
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

async fn postgres_proxy(
    drop_commit: Arc<AtomicBool>,
    traffic: Arc<Traffic>,
) -> (url::Url, tokio::task::JoinHandle<()>) {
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
    let proxy = tokio::spawn(async move {
        while let Ok((front, _)) = listener.accept().await {
            tokio::spawn(proxy_connection(
                front,
                backend.clone(),
                drop_commit.clone(),
                traffic.clone(),
            ));
        }
    });
    (url, proxy)
}

#[tokio::test]
#[ignore = "requires a disposable loopback PostgreSQL database with sslmode=disable"]
async fn writer_recovers_when_postgres_commits_but_the_connection_loses_its_reply() {
    let drop_commit = Arc::new(AtomicBool::new(false));
    let (url, proxy) = postgres_proxy(drop_commit.clone(), Arc::default()).await;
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
        assert_eq!(
            state.get::<_, i32>(0),
            dim_app_server::storage::postgres::FORMAT
        );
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
        dim_app_server::storage::postgres::FORMAT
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
                source: ApprovalSource::Host {
                    operation_id: op_id.into(),
                },
                call: ApprovalCallData {
                    name: "bash".into(),
                    input: Default::default(),
                },
                reason: "confirm".into(),
                env: None,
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
                reason: None,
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

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn postgres_upgrades_format_8_to_10_and_preserves_agent_and_session_skill_selections() {
    use dim_agent_types::AgentProfile;

    let url_file = PathBuf::from(
        std::env::var_os("DIM_TEST_POSTGRES_URL_FILE").expect("DIM_TEST_POSTGRES_URL_FILE"),
    );
    let base_url = std::fs::read_to_string(&url_file)
        .expect("read DIM_TEST_POSTGRES_URL_FILE")
        .trim()
        .to_owned();
    let schema = format!("dim_v8_v10_{}", Uuid::new_v4().simple());
    let (observer, conn) = tokio_postgres::connect(&base_url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    observer
        .batch_execute(&format!("CREATE SCHEMA {schema}"))
        .await
        .unwrap();
    let sep = if base_url.contains('?') { '&' } else { '?' };
    let scoped = format!("{base_url}{sep}options=-csearch_path%3D{schema}");

    let first = PostgresStorage::open(&scoped).await.unwrap();
    let selected = AgentProfile {
        name: "selected".into(),
        description: "selected Agent".into(),
        system_prompt: String::new(),
        tools: Some(vec![]),
        skills: Some(vec!["docs-style".into()]),
        model: None,
    };
    let empty = AgentProfile {
        name: "empty".into(),
        description: "empty Agent".into(),
        system_prompt: String::new(),
        tools: Some(vec![]),
        skills: Some(vec![]),
        model: None,
    };
    let selected_config = SessionConfig {
        cwd: "/tmp/selected".into(),
        skills: Some(vec!["docs-style".into()]),
        ..SessionConfig::default()
    };
    let empty_config = SessionConfig {
        cwd: "/tmp/empty".into(),
        skills: Some(vec![]),
        ..SessionConfig::default()
    };
    let pg = PostgresTimelineStore::new(first.clone());
    pg.create_session("selected-session", &selected_config)
        .await
        .unwrap();
    pg.create_session("empty-session", &empty_config)
        .await
        .unwrap();
    observer
        .execute(
            &format!(
                "INSERT INTO {schema}.agents(agent_id, profile, is_default) VALUES
                    ('selected', $1, TRUE), ('empty', $2, FALSE)"
            ),
            &[
                &serde_json::to_string(&selected).unwrap(),
                &serde_json::to_string(&empty).unwrap(),
            ],
        )
        .await
        .unwrap();
    for (session, agent) in [("selected-session", "selected"), ("empty-session", "empty")] {
        observer
            .execute(
                &format!(
                    "INSERT INTO {schema}.session_owners(session_id, agent_id, protocol_version)
                     VALUES ($1, $2, 4)"
                ),
                &[&session, &agent],
            )
            .await
            .unwrap();
    }
    drop(pg);
    drop(first);
    observer
        .batch_execute(&format!(
            "ALTER TABLE {schema}.agent_sessions DROP COLUMN archived_at_ms;
             DROP TABLE {schema}.plugin_records;
             UPDATE {schema}.dim_store_format SET version = 8 WHERE singleton;"
        ))
        .await
        .unwrap();

    let upgraded = PostgresStorage::open(&scoped).await.unwrap();
    let marker: i32 = observer
        .query_one(
            &format!("SELECT version FROM {schema}.dim_store_format WHERE singleton"),
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert!(
        marker >= 10,
        "the v8 upgrade must write at least v10: {marker}"
    );
    assert_eq!(marker, dim_app_server::storage::postgres::FORMAT);
    let archived_at: Option<i64> = observer
        .query_one(
            &format!(
                "SELECT archived_at_ms FROM {schema}.agent_sessions WHERE session_id='selected-session'"
            ),
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(archived_at, None);
    drop(upgraded);
    let reopened = PostgresStorage::open(&scoped).await.unwrap();
    drop(reopened);

    async fn profile(observer: &tokio_postgres::Client, schema: &str, id: &str) -> AgentProfile {
        let text: String = observer
            .query_one(
                &format!("SELECT profile FROM {schema}.agents WHERE agent_id = $1"),
                &[&id],
            )
            .await
            .unwrap()
            .get(0);
        serde_json::from_str(&text).unwrap()
    }
    async fn config(observer: &tokio_postgres::Client, schema: &str, id: &str) -> SessionConfig {
        let text: String = observer
            .query_one(
                &format!("SELECT config FROM {schema}.agent_sessions WHERE session_id = $1"),
                &[&id],
            )
            .await
            .unwrap()
            .get(0);
        serde_json::from_str(&text).unwrap()
    }
    assert_eq!(
        profile(&observer, &schema, "selected").await.skills,
        selected.skills
    );
    assert_eq!(
        profile(&observer, &schema, "empty").await.skills,
        empty.skills
    );
    assert_eq!(
        config(&observer, &schema, "selected-session").await.skills,
        selected_config.skills
    );
    assert_eq!(
        config(&observer, &schema, "empty-session").await.skills,
        empty_config.skills
    );

    let before_profile = profile(&observer, &schema, "selected").await;
    let before_config = config(&observer, &schema, "selected-session").await;
    let future = dim_app_server::storage::postgres::FORMAT + 1;
    observer
        .execute(
            &format!("UPDATE {schema}.dim_store_format SET version = {future} WHERE singleton"),
            &[],
        )
        .await
        .unwrap();
    let refused = PostgresStorage::open(&scoped)
        .await
        .err()
        .expect("a newer PostgreSQL marker must be refused");
    assert!(
        refused.to_string().contains(&format!(
            "unsupported PostgreSQL Session store format v{future}"
        )),
        "{refused}"
    );
    assert!(
        !refused.to_string().contains("session_read_failed"),
        "{refused}"
    );
    assert_eq!(
        profile(&observer, &schema, "selected").await.skills,
        before_profile.skills
    );
    assert_eq!(
        config(&observer, &schema, "selected-session").await.skills,
        before_config.skills
    );
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn postgres_upgrades_format_9_to_10_and_preserves_archived_skill_selections() {
    use dim_agent_types::AgentProfile;

    let url_file = PathBuf::from(
        std::env::var_os("DIM_TEST_POSTGRES_URL_FILE").expect("DIM_TEST_POSTGRES_URL_FILE"),
    );
    let base_url = std::fs::read_to_string(&url_file)
        .expect("read DIM_TEST_POSTGRES_URL_FILE")
        .trim()
        .to_owned();
    let schema = format!("dim_v9_v10_{}", Uuid::new_v4().simple());
    let (observer, conn) = tokio_postgres::connect(&base_url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    observer
        .batch_execute(&format!("CREATE SCHEMA {schema}"))
        .await
        .unwrap();
    let sep = if base_url.contains('?') { '&' } else { '?' };
    let scoped = format!("{base_url}{sep}options=-csearch_path%3D{schema}");

    let first = PostgresStorage::open(&scoped).await.unwrap();
    let selected = AgentProfile {
        name: "archived-selected".into(),
        description: "archived selected Agent".into(),
        system_prompt: String::new(),
        tools: Some(vec![]),
        skills: Some(vec!["docs-style".into()]),
        model: None,
    };
    let selected_config = SessionConfig {
        cwd: "/tmp/archived-selected".into(),
        skills: Some(vec!["docs-style".into()]),
        ..SessionConfig::default()
    };
    let pg = PostgresTimelineStore::new(first.clone());
    pg.create_session("archived-session", &selected_config)
        .await
        .unwrap();
    observer
        .execute(
            &format!(
                "INSERT INTO {schema}.agents(agent_id, profile, is_default) VALUES
                    ('archived-selected', $1, TRUE)"
            ),
            &[&serde_json::to_string(&selected).unwrap()],
        )
        .await
        .unwrap();
    observer
        .execute(
            &format!(
                "INSERT INTO {schema}.session_owners(session_id, agent_id, protocol_version)
                 VALUES ('archived-session', 'archived-selected', 4)"
            ),
            &[],
        )
        .await
        .unwrap();
    observer
        .execute(
            &format!(
                "UPDATE {schema}.agent_sessions SET archived_at_ms=1700000000000
                 WHERE session_id='archived-session'"
            ),
            &[],
        )
        .await
        .unwrap();
    drop(pg);
    drop(first);
    observer
        .batch_execute(&format!("DROP TABLE {schema}.plugin_records"))
        .await
        .unwrap();
    observer
        .execute(
            &format!("UPDATE {schema}.dim_store_format SET version = 9 WHERE singleton"),
            &[],
        )
        .await
        .unwrap();

    let upgraded = PostgresStorage::open(&scoped).await.unwrap();
    let marker: i32 = observer
        .query_one(
            &format!("SELECT version FROM {schema}.dim_store_format WHERE singleton"),
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert!(
        marker >= 10,
        "the v9 upgrade must write at least v10: {marker}"
    );
    assert_eq!(marker, dim_app_server::storage::postgres::FORMAT);
    drop(upgraded);
    let reopened = PostgresStorage::open(&scoped).await.unwrap();
    drop(reopened);

    async fn profile(observer: &tokio_postgres::Client, schema: &str, id: &str) -> AgentProfile {
        let text: String = observer
            .query_one(
                &format!("SELECT profile FROM {schema}.agents WHERE agent_id = $1"),
                &[&id],
            )
            .await
            .unwrap()
            .get(0);
        serde_json::from_str(&text).unwrap()
    }
    async fn config(observer: &tokio_postgres::Client, schema: &str, id: &str) -> SessionConfig {
        let text: String = observer
            .query_one(
                &format!("SELECT config FROM {schema}.agent_sessions WHERE session_id = $1"),
                &[&id],
            )
            .await
            .unwrap()
            .get(0);
        serde_json::from_str(&text).unwrap()
    }
    let archived_at: Option<i64> = observer
        .query_one(
            &format!(
                "SELECT archived_at_ms FROM {schema}.agent_sessions WHERE session_id='archived-session'"
            ),
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(
        profile(&observer, &schema, "archived-selected")
            .await
            .skills,
        selected.skills
    );
    assert_eq!(
        config(&observer, &schema, "archived-session").await.skills,
        selected_config.skills
    );
    assert_eq!(archived_at, Some(1_700_000_000_000));
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn postgres_upgrades_format_10_to_11_and_refuses_future_format() {
    let url_file = PathBuf::from(
        std::env::var_os("DIM_TEST_POSTGRES_URL_FILE").expect("DIM_TEST_POSTGRES_URL_FILE"),
    );
    let base_url = std::fs::read_to_string(&url_file)
        .expect("read DIM_TEST_POSTGRES_URL_FILE")
        .trim()
        .to_owned();
    let schema = format!("dim_v10_v11_{}", Uuid::new_v4().simple());
    let (observer, conn) = tokio_postgres::connect(&base_url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    observer
        .batch_execute(&format!("CREATE SCHEMA {schema}"))
        .await
        .unwrap();
    let sep = if base_url.contains('?') { '&' } else { '?' };
    let scoped = format!("{base_url}{sep}options=-csearch_path%3D{schema}");

    let first = PostgresStorage::open(&scoped).await.unwrap();
    let pg = PostgresTimelineStore::new(first.clone());
    pg.create_session("v10-session", &SessionConfig::default())
        .await
        .unwrap();
    drop(pg);
    drop(first);

    observer
        .batch_execute(&format!("DROP TABLE {schema}.plugin_records"))
        .await
        .unwrap();
    observer
        .execute(
            &format!("UPDATE {schema}.dim_store_format SET version = 10 WHERE singleton"),
            &[],
        )
        .await
        .unwrap();

    let upgraded = PostgresStorage::open(&scoped).await.unwrap();
    let marker: i32 = observer
        .query_one(
            &format!("SELECT version FROM {schema}.dim_store_format WHERE singleton"),
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert!(
        marker >= 11,
        "the v10 upgrade must write at least v11: {marker}"
    );
    assert_eq!(marker, dim_app_server::storage::postgres::FORMAT);
    let count: i64 = observer
        .query_one(
            &format!("SELECT count(*) FROM {schema}.agent_sessions WHERE session_id='v10-session'"),
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(count, 1);
    drop(upgraded);

    let future = dim_app_server::storage::postgres::FORMAT + 1;
    observer
        .execute(
            &format!("UPDATE {schema}.dim_store_format SET version = {future} WHERE singleton"),
            &[],
        )
        .await
        .unwrap();
    let refused = PostgresStorage::open(&scoped)
        .await
        .err()
        .expect("a newer PostgreSQL marker must be refused");
    assert!(
        refused.to_string().contains(&format!(
            "unsupported PostgreSQL Session store format v{future}"
        )),
        "{refused}"
    );
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn postgres_upgrades_format_4_to_5_as_pure_marker_and_persists_input_references() {
    let url_file = PathBuf::from(
        std::env::var_os("DIM_TEST_POSTGRES_URL_FILE").expect("DIM_TEST_POSTGRES_URL_FILE"),
    );
    let base_url = std::fs::read_to_string(&url_file)
        .expect("read DIM_TEST_POSTGRES_URL_FILE")
        .trim()
        .to_owned();
    let schema = format!("dim_v4_v5_{}", Uuid::new_v4().simple());
    let (observer, conn) = tokio_postgres::connect(&base_url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    observer
        .batch_execute(&format!("CREATE SCHEMA {schema}"))
        .await
        .unwrap();
    let sep = if base_url.contains('?') { '&' } else { '?' };
    let scoped = format!("{base_url}{sep}options=-csearch_path%3D{schema}");

    let first = PostgresStorage::open(&scoped).await.unwrap();
    let version: i32 = observer
        .query_one(
            &format!("SELECT version FROM {schema}.dim_store_format WHERE singleton"),
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(version, dim_app_server::storage::postgres::FORMAT);
    drop(first);

    observer
        .batch_execute(&format!("DROP TABLE {schema}.plugin_records"))
        .await
        .unwrap();
    observer
        .execute(
            &format!("UPDATE {schema}.dim_store_format SET version = 4 WHERE singleton"),
            &[],
        )
        .await
        .unwrap();

    let upgraded = PostgresStorage::open(&scoped).await.unwrap();
    let after: i32 = observer
        .query_one(
            &format!("SELECT version FROM {schema}.dim_store_format WHERE singleton"),
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(after, dim_app_server::storage::postgres::FORMAT);

    let pg = PostgresTimelineStore::new(upgraded.clone());
    pg.create_session("s1", &SessionConfig::default())
        .await
        .unwrap();
    let mut with_ref = InputMessageData::text("pg ref", Some(InputMode::Queue));
    with_ref.references = vec![dim_agent_types::InputReference::Session {
        session_id: "pg-target".into(),
    }];
    let record = StoredEvent {
        event: Arc::new(AgentEvent {
            id: "in-pg-1".into(),
            sequence: 1,
            create_at: 1000,
            tags: None,
            parent_call_id: None,
            kind: EventKind::InputMessage(with_ref.clone()),
        }),
        batch_end: 1,
        trace: None,
    };
    publish(
        pg.as_ref(),
        &TimelineKey {
            session_id: "s1".into(),
            branch_id: "main".into(),
        },
        &[record],
    )
    .await
    .unwrap();
    let read = pg
        .query(
            &TimelineReadScope {
                key: TimelineKey {
                    session_id: "s1".into(),
                    branch_id: "main".into(),
                },
                through: 1,
                segments: vec![TimelineReadSegment {
                    branch_id: "main".into(),
                    from: 1,
                    through: 1,
                    stored_through: 1,
                    tail: vec![],
                }],
            },
            &query_ascending(None),
            Some(&page(1)),
        )
        .await
        .unwrap();
    let QueryOutput::Events { events } = read.result else {
        panic!("expected events");
    };
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event.kind, EventKind::InputMessage(with_ref));

    observer
        .execute(
            &format!(
                "INSERT INTO {schema}.agents (agent_id, profile, is_default) \
                 VALUES ('default', '{{}}', TRUE)"
            ),
            &[],
        )
        .await
        .unwrap();
    for id in ["pg-single", "pg-multi", "pg-forked"] {
        pg.create_session(id, &SessionConfig::default())
            .await
            .unwrap();
        observer
            .execute(
                &format!(
                    "UPDATE {schema}.agent_sessions SET origin = 'client' WHERE session_id = $1"
                ),
                &[&id],
            )
            .await
            .unwrap();
        observer
            .execute(
                &format!(
                    "INSERT INTO {schema}.session_owners (session_id, agent_id, protocol_version) \
                     VALUES ($1, 'default', 4)"
                ),
                &[&id],
            )
            .await
            .unwrap();
    }
    publish(
        pg.as_ref(),
        &TimelineKey {
            session_id: "pg-single".into(),
            branch_id: "main".into(),
        },
        &[
            StoredEvent {
                event: Arc::new(AgentEvent {
                    id: "pg-single-in-1".into(),
                    sequence: 1,
                    create_at: 1001,
                    tags: None,
                    parent_call_id: None,
                    kind: EventKind::InputMessage(InputMessageData::text(
                        "single prompt",
                        Some(InputMode::Queue),
                    )),
                }),
                batch_end: 2,
                trace: None,
            },
            event(2, 2, "pg-single-txt-2".into(), "single body"),
        ],
    )
    .await
    .unwrap();

    for (session_id, branch_id) in [
        ("pg-multi", "side-old"),
        ("pg-multi", "side"),
        ("pg-forked", "side"),
    ] {
        observer
            .execute(
                &format!(
                    "INSERT INTO {schema}.timeline_branches \
                     (session_id, branch_id, parent, branch_point, create_anchor, sequence) \
                     VALUES ($1, $2, 'main', 1, 1, 0)"
                ),
                &[&session_id, &branch_id],
            )
            .await
            .unwrap();
    }
    publish(
        pg.as_ref(),
        &TimelineKey {
            session_id: "pg-multi".into(),
            branch_id: "main".into(),
        },
        &[
            StoredEvent {
                event: Arc::new(AgentEvent {
                    id: "pg-multi-in-1".into(),
                    sequence: 1,
                    create_at: 1001,
                    tags: None,
                    parent_call_id: None,
                    kind: EventKind::InputMessage(InputMessageData::text(
                        "multi root prompt",
                        Some(InputMode::Queue),
                    )),
                }),
                batch_end: 5,
                trace: None,
            },
            StoredEvent {
                event: Arc::new(AgentEvent {
                    id: "pg-multi-def-2".into(),
                    sequence: 2,
                    create_at: 1002,
                    tags: None,
                    parent_call_id: None,
                    kind: EventKind::BranchDefault(BranchDefaultData {
                        branch: "side-old".into(),
                        from: Some("main".into()),
                        source: BranchSource::User {
                            operation_id: "op-default".into(),
                        },
                    }),
                }),
                batch_end: 5,
                trace: None,
            },
            event(3, 5, "pg-multi-txt-3".into(), "mid conversation"),
            StoredEvent {
                event: Arc::new(AgentEvent {
                    id: "pg-multi-def-4".into(),
                    sequence: 4,
                    create_at: 1004,
                    tags: None,
                    parent_call_id: None,
                    kind: EventKind::BranchDefault(BranchDefaultData {
                        branch: "side".into(),
                        from: Some("side-old".into()),
                        source: BranchSource::User {
                            operation_id: "op-default".into(),
                        },
                    }),
                }),
                batch_end: 5,
                trace: None,
            },
            event(5, 5, "pg-multi-txt-5".into(), "post switch conversation"),
        ],
    )
    .await
    .unwrap();
    publish(
        pg.as_ref(),
        &TimelineKey {
            session_id: "pg-multi".into(),
            branch_id: "side".into(),
        },
        &[event(1, 1, "pg-multi-side-1".into(), "side secret body")],
    )
    .await
    .unwrap();
    observer
        .execute(
            &format!(
                "INSERT INTO {schema}.timeline_events \
                 (session_id, branch_id, sequence, batch_end, event_id, uuid_id, kind, \
                  created_at, context_render, context_state, is_activity, default_branch) \
                 SELECT 'pg-multi', 'main', i, i, convert_to('pg-multi-' || i, 'UTF8'), FALSE, \
                        CASE WHEN i % 100 = 0 THEN 'branch/default' ELSE 'text' END, \
                        1005 + i, FALSE, FALSE, FALSE, \
                        CASE WHEN i % 100 = 0 THEN \
                            CASE WHEN i % 200 = 0 THEN 'side' ELSE 'side-old' END \
                        END \
                 FROM generate_series(6, 10000) AS i"
            ),
            &[],
        )
        .await
        .unwrap();
    observer
        .execute(
            &format!(
                "UPDATE {schema}.timeline_branches SET sequence = 10000 \
                 WHERE session_id = 'pg-multi' AND branch_id = 'main'"
            ),
            &[],
        )
        .await
        .unwrap();

    publish(
        pg.as_ref(),
        &TimelineKey {
            session_id: "pg-forked".into(),
            branch_id: "main".into(),
        },
        &[
            StoredEvent {
                event: Arc::new(AgentEvent {
                    id: "pg-forked-def-1".into(),
                    sequence: 1,
                    create_at: 1001,
                    tags: None,
                    parent_call_id: None,
                    kind: EventKind::BranchDefault(BranchDefaultData {
                        branch: "side".into(),
                        from: Some("main".into()),
                        source: BranchSource::User {
                            operation_id: "op-default".into(),
                        },
                    }),
                }),
                batch_end: 2,
                trace: None,
            },
            StoredEvent {
                event: Arc::new(AgentEvent {
                    id: "pg-forked-2".into(),
                    sequence: 2,
                    create_at: 1002,
                    tags: None,
                    parent_call_id: None,
                    kind: EventKind::SessionForked(SessionForkedData {}),
                }),
                batch_end: 2,
                trace: None,
            },
        ],
    )
    .await
    .unwrap();
    publish(
        pg.as_ref(),
        &TimelineKey {
            session_id: "pg-forked".into(),
            branch_id: "side".into(),
        },
        &[event(1, 1, "pg-forked-side-1".into(), "side body")],
    )
    .await
    .unwrap();

    let hosts = vec!["default".to_owned()];
    let empty_live = std::collections::HashSet::new();
    let (single_targets, single_sql) = upgraded
        .thread_reference_targets_with_sql_log(
            &["pg-single".to_owned()],
            4,
            &hosts,
            &empty_live,
            tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(single_targets["pg-single"].default_branch_id, "main");
    assert_eq!(single_targets["pg-single"].as_of, 2);
    assert!(
        !single_sql
            .iter()
            .any(|sql| sql.contains("timeline_events") || sql.contains("timeline_payloads")),
        "unloaded single-branch PG lookup must read zero timeline_events or timeline_payloads: {single_sql:?}"
    );

    let (multi_targets, multi_sql) = upgraded
        .thread_reference_targets_with_sql_log(
            &["pg-multi".to_owned(), "pg-forked".to_owned()],
            4,
            &hosts,
            &empty_live,
            tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(multi_targets["pg-multi"].default_branch_id, "side");
    assert_eq!(multi_targets["pg-multi"].as_of, 1);
    assert_eq!(multi_targets["pg-forked"].default_branch_id, "main");
    assert_eq!(multi_targets["pg-forked"].as_of, 2);
    assert!(
        !multi_sql.iter().any(|sql| sql.contains("timeline_payloads")
            || sql.contains("timeline_inputs")
            || sql.contains("timeline_outputs")
            || sql.contains("timeline_tool_results")
            || sql.contains("timeline_facts")
            || sql.contains("body")),
        "unloaded multi-branch PG lookup must never touch timeline_payloads or conversation bodies: {multi_sql:?}"
    );

    observer
        .batch_execute(&format!("VACUUM ANALYZE {schema}.timeline_events;"))
        .await
        .unwrap();
    observer
        .batch_execute(&format!(
            "BEGIN READ ONLY; SET LOCAL search_path TO {schema};"
        ))
        .await
        .unwrap();
    let explain_rows = observer
        .query(
            &format!(
                "EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF) {THREAD_TARGET_DEFAULT_SQL}"
            ),
            &[&vec!["pg-multi".to_owned()]],
        )
        .await
        .unwrap();
    observer.batch_execute("COMMIT;").await.unwrap();
    let plan: Vec<String> = explain_rows.into_iter().map(|row| row.get(0)).collect();
    let event_scans: Vec<u64> = plan
        .iter()
        .filter(|line| {
            line.contains("on timeline_events") || line.contains("on timeline_event_kinds")
        })
        .map(|line| {
            let after = line
                .split("actual rows=")
                .nth(1)
                .unwrap_or_else(|| panic!("expected actual rows in plan line: {line}"));
            let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
            digits
                .parse::<u64>()
                .unwrap_or_else(|_| panic!("expected integer actual rows in plan line: {line}"))
        })
        .collect();
    assert!(
        !event_scans.is_empty() && event_scans.iter().all(|&rows| rows <= 1),
        "each timeline_events scan must read at most 1 row per target: {event_scans:?}, plan={plan:?}"
    );
    assert!(
        plan.iter().any(|line| {
            line.contains("using timeline_event_kinds") && line.contains("Backward")
        }),
        "PG multi-branch default lookup must use backward timeline_event_kinds scan: {plan:?}"
    );
    assert!(
        plan.iter()
            .any(|line| line.contains("using timeline_events_pkey")),
        "PG multi-branch default lookup must point-read default_branch via primary key: {plan:?}"
    );
    assert!(
        !plan.iter().any(|line| line.contains("Seq Scan")
            || line.contains("Bitmap Heap Scan")
            || line.contains("Bitmap Index Scan")
            || line.contains("Sort")),
        "PG multi-branch default lookup must not scan or sort switch history: {plan:?}"
    );
    assert!(
        !plan.iter().any(|line| line.contains("timeline_payloads")
            || line.contains("timeline_inputs")
            || line.contains("timeline_outputs")
            || line.contains("timeline_tool_results")
            || line.contains("timeline_facts")),
        "PG multi-branch default lookup plan must not touch timeline_payloads: {plan:?}"
    );

    observer
        .execute(&format!("DELETE FROM {schema}.timeline_payloads"), &[])
        .await
        .unwrap();
    let (after_wipe, _) = upgraded
        .thread_reference_targets_with_sql_log(
            &[
                "pg-single".to_owned(),
                "pg-multi".to_owned(),
                "pg-forked".to_owned(),
            ],
            4,
            &hosts,
            &empty_live,
            tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(after_wipe["pg-single"].default_branch_id, "main");
    assert_eq!(after_wipe["pg-single"].as_of, 2);
    assert_eq!(after_wipe["pg-multi"].default_branch_id, "side");
    assert_eq!(after_wipe["pg-multi"].as_of, 1);
    assert_eq!(after_wipe["pg-forked"].default_branch_id, "main");
    assert_eq!(after_wipe["pg-forked"].as_of, 2);

    pg.shutdown().await.unwrap();

    let future = dim_app_server::storage::postgres::FORMAT + 1;
    observer
        .execute(
            &format!("UPDATE {schema}.dim_store_format SET version = {future} WHERE singleton"),
            &[],
        )
        .await
        .unwrap();
    let refused = PostgresStorage::open(&scoped)
        .await
        .err()
        .expect("future format must be rejected");
    assert!(
        refused.to_string().contains(&format!("v{future}")),
        "{refused}"
    );

    observer
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn postgres_upgrades_format_5_to_6_and_persists_approval_denial_reason() {
    let url_file = PathBuf::from(
        std::env::var_os("DIM_TEST_POSTGRES_URL_FILE").expect("DIM_TEST_POSTGRES_URL_FILE"),
    );
    let base_url = std::fs::read_to_string(&url_file)
        .expect("read DIM_TEST_POSTGRES_URL_FILE")
        .trim()
        .to_owned();
    let schema = format!("dim_v5_v6_{}", Uuid::new_v4().simple());
    let (observer, conn) = tokio_postgres::connect(&base_url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    observer
        .batch_execute(&format!("CREATE SCHEMA {schema}"))
        .await
        .unwrap();
    let sep = if base_url.contains('?') { '&' } else { '?' };
    let scoped = format!("{base_url}{sep}options=-csearch_path%3D{schema}");

    let first = PostgresStorage::open(&scoped).await.unwrap();
    let pg = PostgresTimelineStore::new(first.clone());
    pg.create_session("s1", &SessionConfig::default())
        .await
        .unwrap();
    let legacy = ApprovalRespondData {
        approval_id: "ap-legacy".into(),
        decision: ApprovalDecision::Deny,
        reason: None,
    };
    publish(
        pg.as_ref(),
        &TimelineKey {
            session_id: "s1".into(),
            branch_id: "main".into(),
        },
        &[StoredEvent {
            event: Arc::new(AgentEvent {
                id: "ap-pg-1".into(),
                sequence: 1,
                create_at: 1000,
                tags: None,
                parent_call_id: None,
                kind: EventKind::ApprovalRespond(legacy.clone()),
            }),
            batch_end: 1,
            trace: None,
        }],
    )
    .await
    .unwrap();
    observer
        .execute(
            &format!(
                "INSERT INTO {schema}.session_grants (session_id, path, kind, mode) VALUES ('s1', '/tmp/existing-v6-grant', 'file', 'read')"
            ),
            &[],
        )
        .await
        .unwrap();
    pg.shutdown().await.unwrap();
    drop(pg);
    drop(first);

    observer
        .batch_execute(&format!(
            "DROP TABLE {schema}.workspace_grants;
             ALTER TABLE {schema}.session_grants DROP CONSTRAINT IF EXISTS session_grants_pkey;
             ALTER TABLE {schema}.session_grants ADD PRIMARY KEY (session_id, path);
             DROP TABLE {schema}.plugin_records;
             UPDATE {schema}.dim_store_format SET version = 6 WHERE singleton;"
        ))
        .await
        .unwrap();

    let upgraded = PostgresStorage::open(&scoped).await.unwrap();
    let after: i32 = observer
        .query_one(
            &format!("SELECT version FROM {schema}.dim_store_format WHERE singleton"),
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(after, dim_app_server::storage::postgres::FORMAT);
    let pg = PostgresTimelineStore::new(upgraded.clone());
    observer
        .batch_execute(&format!(
            "INSERT INTO {schema}.session_grants (session_id, path, kind, mode) VALUES
                ('s1', '/tmp/shared-v7', 'file', 'write'),
                ('s1', '/tmp/shared-v7', 'dir', 'read');
             INSERT INTO {schema}.workspace_grants (workspace_root, path, kind, mode, created_at_ms) VALUES
                ('/tmp/ws-v7', '/tmp/shared-v7', 'file', 'read', 1),
                ('/tmp/ws-v7', '/tmp/shared-v7', 'dir', 'write', 2);"
        ))
        .await
        .unwrap();
    let with_reason = ApprovalRespondData {
        approval_id: "ap-reason".into(),
        decision: ApprovalDecision::Deny,
        reason: Some("use pnpm instead of npm".into()),
    };
    publish(
        pg.as_ref(),
        &TimelineKey {
            session_id: "s1".into(),
            branch_id: "main".into(),
        },
        &[StoredEvent {
            event: Arc::new(AgentEvent {
                id: "ap-pg-2".into(),
                sequence: 2,
                create_at: 2000,
                tags: None,
                parent_call_id: None,
                kind: EventKind::ApprovalRespond(with_reason.clone()),
            }),
            batch_end: 2,
            trace: None,
        }],
    )
    .await
    .unwrap();
    pg.shutdown().await.unwrap();
    drop(pg);
    drop(upgraded);

    let reopened = PostgresStorage::open(&scoped).await.unwrap();
    let pg = PostgresTimelineStore::new(reopened);
    let read = pg
        .query(
            &TimelineReadScope {
                key: TimelineKey {
                    session_id: "s1".into(),
                    branch_id: "main".into(),
                },
                through: 2,
                segments: vec![TimelineReadSegment {
                    branch_id: "main".into(),
                    from: 1,
                    through: 2,
                    stored_through: 2,
                    tail: vec![],
                }],
            },
            &query_ascending(None),
            Some(&page(2)),
        )
        .await
        .unwrap();
    let QueryOutput::Events { events } = read.result else {
        panic!("expected events");
    };
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].event.kind, EventKind::ApprovalRespond(legacy));
    assert_eq!(
        events[1].event.kind,
        EventKind::ApprovalRespond(with_reason)
    );
    let reopened_grant_count: i64 = observer
        .query_one(
            &format!("SELECT COUNT(*) FROM {schema}.session_grants WHERE session_id = 's1'"),
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(reopened_grant_count, 3);
    let reopened_ws_count: i64 = observer
        .query_one(
            &format!(
                "SELECT COUNT(*) FROM {schema}.workspace_grants WHERE workspace_root = '/tmp/ws-v7'"
            ),
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(reopened_ws_count, 2);
    pg.shutdown().await.unwrap();

    let future = dim_app_server::storage::postgres::FORMAT + 1;
    observer
        .execute(
            &format!("UPDATE {schema}.dim_store_format SET version = {future} WHERE singleton"),
            &[],
        )
        .await
        .unwrap();
    let refused = PostgresStorage::open(&scoped)
        .await
        .err()
        .expect("future format must be rejected");
    assert!(
        refused.to_string().contains(&format!(
            "unsupported PostgreSQL Session store format v{future}"
        )),
        "{refused}"
    );

    observer
        .batch_execute(&format!("DROP TABLE {schema}.plugin_records"))
        .await
        .unwrap();
    observer
        .execute(
            &format!("UPDATE {schema}.dim_store_format SET version = 7 WHERE singleton"),
            &[],
        )
        .await
        .unwrap();
    let upgraded_v8 = PostgresStorage::open(&scoped).await.unwrap();
    let after_v8: i32 = observer
        .query_one(
            &format!("SELECT version FROM {schema}.dim_store_format WHERE singleton"),
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(after_v8, dim_app_server::storage::postgres::FORMAT);
    let pg = PostgresTimelineStore::new(upgraded_v8.clone());
    let review_fact = dim_agent_types::ExtensionEvent::new(
        "auto-review",
        "decision",
        serde_json::json!({
            "callId": "pg-c1",
            "toolName": "exec",
            "outcome": "allow",
            "reason": "safe command",
        }),
    )
    .unwrap();
    let perm_fact = dim_agent_types::PermissionChangedData {
        policy: dim_agent_types::PermissionPolicy {
            preset: dim_agent_types::PermissionPreset::AutoReview,
            ..Default::default()
        },
    };
    publish(
        pg.as_ref(),
        &TimelineKey {
            session_id: "s1".into(),
            branch_id: "main".into(),
        },
        &[
            StoredEvent {
                event: Arc::new(AgentEvent {
                    id: "pg-v8-perm".into(),
                    sequence: 3,
                    create_at: 3000,
                    tags: None,
                    parent_call_id: None,
                    kind: EventKind::PermissionChanged(perm_fact.clone()),
                }),
                batch_end: 4,
                trace: None,
            },
            StoredEvent {
                event: Arc::new(AgentEvent {
                    id: "pg-v8-review".into(),
                    sequence: 4,
                    create_at: 3002,
                    tags: None,
                    parent_call_id: None,
                    kind: EventKind::Extension(review_fact.clone()),
                }),
                batch_end: 4,
                trace: None,
            },
        ],
    )
    .await
    .unwrap();
    pg.shutdown().await.unwrap();
    drop(pg);
    drop(upgraded_v8);

    let reopened_v8 = PostgresStorage::open(&scoped).await.unwrap();
    let pg = PostgresTimelineStore::new(reopened_v8);
    let read = pg
        .query(
            &TimelineReadScope {
                key: TimelineKey {
                    session_id: "s1".into(),
                    branch_id: "main".into(),
                },
                through: 4,
                segments: vec![TimelineReadSegment {
                    branch_id: "main".into(),
                    from: 3,
                    through: 4,
                    stored_through: 4,
                    tail: vec![],
                }],
            },
            &query_ascending(None),
            Some(&page(4)),
        )
        .await
        .unwrap();
    let QueryOutput::Events { events } = read.result else {
        panic!("expected events");
    };
    assert_eq!(events.len(), 2);
    assert_eq!(
        events[0].event.kind,
        EventKind::PermissionChanged(perm_fact)
    );
    assert_eq!(events[1].event.kind, EventKind::Extension(review_fact));
    pg.shutdown().await.unwrap();

    observer
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn set_branch_title_matches_sqlite_and_preserves_branch_create_event() {
    let url_file = PathBuf::from(
        std::env::var_os("DIM_TEST_POSTGRES_URL_FILE").expect("DIM_TEST_POSTGRES_URL_FILE"),
    );
    let home = tempfile::tempdir().unwrap();
    let postgres = PostgresStorage::open_url_file(&url_file).await.unwrap();
    postgres.set_output_root(home.path().to_owned()).unwrap();
    let pg = PostgresTimelineStore::new(postgres);
    let sqlite = SqliteStorage::open(home.path().join("comparison.sqlite")).unwrap();
    let local = SqliteTimelineStore::new(sqlite);
    let session_id = Uuid::new_v4().to_string();
    let main_key = TimelineKey {
        session_id: session_id.clone(),
        branch_id: "main".into(),
    };
    let child_key = TimelineKey {
        session_id: session_id.clone(),
        branch_id: "child-1".into(),
    };
    let create = StoredEvent {
        event: Arc::new(AgentEvent {
            id: Uuid::now_v7().to_string(),
            sequence: 1,
            create_at: 1,
            tags: None,
            parent_call_id: None,
            kind: EventKind::BranchCreate(dim_agent_types::BranchCreateData {
                replace: false,
                at: dim_agent_types::BranchCreateAt::Create {},
                source: BranchSource::User {
                    operation_id: "op-create".into(),
                },
                branch: "child-1".into(),
                prompt: "initial prompt".into(),
                title: Some("initial title".into()),
                creation_key: None,
            }),
        }),
        batch_end: 1,
        trace: None,
    };

    for store in [pg.as_ref() as &dyn TimelineStore, local.as_ref()] {
        store
            .create_session(&session_id, &SessionConfig::default())
            .await
            .unwrap();
        publish(store, &main_key, std::slice::from_ref(&create))
            .await
            .unwrap();
        store
            .set_branch_title(&child_key, "updated title")
            .await
            .unwrap();

        let branches = store.branches(&session_id).await.unwrap();
        let child = branches.iter().find(|b| b.info.id == "child-1").unwrap();
        assert_eq!(child.info.title.as_deref(), Some("updated title"));
        assert!(matches!(
            store.set_branch_title(&main_key, "root").await,
            Err(AgentError::InvalidInput(_))
        ));
        assert!(matches!(
            store
                .set_branch_title(
                    &TimelineKey {
                        session_id: session_id.clone(),
                        branch_id: "unknown".into(),
                    },
                    "valid"
                )
                .await,
            Err(AgentError::UnknownBranch(_))
        ));

        let read = store
            .query(
                &TimelineReadScope {
                    key: main_key.clone(),
                    through: 1,
                    segments: vec![TimelineReadSegment {
                        branch_id: "main".into(),
                        from: 1,
                        through: 1,
                        stored_through: 1,
                        tail: vec![],
                    }],
                },
                &query_ascending(None),
                Some(&page(1)),
            )
            .await
            .unwrap();
        let QueryOutput::Events { events } = read.result else {
            panic!("expected events");
        };
        let EventKind::BranchCreate(data) = &events[0].event.kind else {
            panic!("expected branch/create");
        };
        assert_eq!(data.title.as_deref(), Some("initial title"));
    }

    pg.shutdown().await.unwrap();
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn postgres_upgrades_format_12_to_13_and_refuses_future_format() {
    let url_file = PathBuf::from(
        std::env::var_os("DIM_TEST_POSTGRES_URL_FILE").expect("DIM_TEST_POSTGRES_URL_FILE"),
    );
    let base_url = std::fs::read_to_string(&url_file)
        .expect("read DIM_TEST_POSTGRES_URL_FILE")
        .trim()
        .to_owned();
    let schema = format!("dim_v12_v13_{}", Uuid::new_v4().simple());
    let (observer, conn) = tokio_postgres::connect(&base_url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    observer
        .batch_execute(&format!("CREATE SCHEMA {schema}"))
        .await
        .unwrap();
    let sep = if base_url.contains('?') { '&' } else { '?' };
    let scoped = format!("{base_url}{sep}options=-csearch_path%3D{schema}");

    let first = PostgresStorage::open(&scoped).await.unwrap();
    let pg = PostgresTimelineStore::new(first.clone());
    pg.create_session("v12-session", &SessionConfig::default())
        .await
        .unwrap();
    drop(pg);
    drop(first);

    observer
        .batch_execute(&format!("DROP TABLE {schema}.plugin_records"))
        .await
        .unwrap();
    observer
        .execute(
            &format!("UPDATE {schema}.dim_store_format SET version = 12 WHERE singleton"),
            &[],
        )
        .await
        .unwrap();

    let upgraded = PostgresStorage::open(&scoped).await.unwrap();
    let marker: i32 = observer
        .query_one(
            &format!("SELECT version FROM {schema}.dim_store_format WHERE singleton"),
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert!(
        marker >= 13,
        "the v12 upgrade must write at least v13: {marker}"
    );
    assert_eq!(marker, dim_app_server::storage::postgres::FORMAT);
    let count: i64 = observer
        .query_one(
            &format!("SELECT count(*) FROM {schema}.agent_sessions WHERE session_id='v12-session'"),
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(count, 1);
    drop(upgraded);

    let future = dim_app_server::storage::postgres::FORMAT + 1;
    observer
        .execute(
            &format!("UPDATE {schema}.dim_store_format SET version = {future} WHERE singleton"),
            &[],
        )
        .await
        .unwrap();
    let refused = PostgresStorage::open(&scoped)
        .await
        .err()
        .expect("a newer PostgreSQL marker must be refused");
    assert!(
        refused.to_string().contains(&format!(
            "unsupported PostgreSQL Session store format v{future}"
        )),
        "{refused}"
    );
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn postgres_upgrades_v13_through_v15_and_refuses_future_format() {
    for from in [13, 14, 15] {
        check_approval_upgrade(from).await;
    }
}

async fn check_approval_upgrade(from: i32) {
    let url_file = PathBuf::from(
        std::env::var_os("DIM_TEST_POSTGRES_URL_FILE").expect("DIM_TEST_POSTGRES_URL_FILE"),
    );
    let base_url = std::fs::read_to_string(&url_file)
        .expect("read DIM_TEST_POSTGRES_URL_FILE")
        .trim()
        .to_owned();
    let schema = format!("dim_v{from}_approval_{}", Uuid::new_v4().simple());
    let (observer, conn) = tokio_postgres::connect(&base_url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    observer
        .batch_execute(&format!("CREATE SCHEMA {schema}"))
        .await
        .unwrap();
    let sep = if base_url.contains('?') { '&' } else { '?' };
    let scoped = format!("{base_url}{sep}options=-csearch_path%3D{schema}");

    let first = PostgresStorage::open(&scoped).await.unwrap();
    let pg = PostgresTimelineStore::new(first.clone());
    pg.create_session("existing", &SessionConfig::default())
        .await
        .unwrap();
    let main = TimelineKey {
        session_id: "existing".into(),
        branch_id: "main".into(),
    };
    let approval = |sequence, kind| StoredEvent {
        event: Arc::new(AgentEvent {
            id: format!("approval-{sequence}"),
            sequence,
            create_at: sequence,
            tags: None,
            parent_call_id: None,
            kind,
        }),
        batch_end: sequence,
        trace: None,
    };
    publish(
        pg.as_ref(),
        &main,
        &[approval(1, approval_sources::legacy())],
    )
    .await
    .unwrap();
    pg.shutdown().await.unwrap();
    drop(pg);
    drop(first);

    observer
        .batch_execute(&format!("DROP TABLE {schema}.plugin_records"))
        .await
        .unwrap();
    observer
        .execute(
            &format!("UPDATE {schema}.dim_store_format SET version = $1 WHERE singleton"),
            &[&from],
        )
        .await
        .unwrap();

    let upgraded = PostgresStorage::open(&scoped).await.unwrap();
    let marker: i32 = observer
        .query_one(
            &format!("SELECT version FROM {schema}.dim_store_format WHERE singleton"),
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert!(
        marker >= 15,
        "the v{from} upgrade must write at least v15: {marker}"
    );
    assert_eq!(marker, dim_app_server::storage::postgres::FORMAT);
    let count: i64 = observer
        .query_one(
            &format!("SELECT count(*) FROM {schema}.agent_sessions WHERE session_id='existing'"),
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(count, 1);
    let pg = PostgresTimelineStore::new(upgraded);
    publish(pg.as_ref(), &main, &[approval(2, approval_sources::turn())])
        .await
        .unwrap();
    pg.shutdown().await.unwrap();
    drop(pg);

    let reopened = PostgresTimelineStore::new(PostgresStorage::open(&scoped).await.unwrap());
    let rows = dim_agent_runtime::testing::store_records(reopened.as_ref(), &main, 1..=2)
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].event.kind, approval_sources::legacy());
    assert_eq!(rows[1].event.kind, approval_sources::turn());
    reopened.shutdown().await.unwrap();
    drop(reopened);

    let future = dim_app_server::storage::postgres::FORMAT + 1;
    observer
        .execute(
            &format!("UPDATE {schema}.dim_store_format SET version = {future} WHERE singleton"),
            &[],
        )
        .await
        .unwrap();
    let refused = PostgresStorage::open(&scoped)
        .await
        .err()
        .expect("a newer PostgreSQL marker must be refused");
    assert!(
        refused.to_string().contains(&format!(
            "unsupported PostgreSQL Session store format v{future}"
        )),
        "{refused}"
    );
    let untouched = observer.query_one(
        &format!("SELECT version, (SELECT count(*) FROM {schema}.timeline_events) FROM {schema}.dim_store_format"),
        &[],
    ).await.unwrap();
    assert_eq!(untouched.get::<_, i32>(0), future);
    assert_eq!(untouched.get::<_, i64>(1), 2);
    observer
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
}

mod restore;
