//! Local Docker parity and recovery flow. Supply DIM_TEST_POSTGRES_URL_FILE and run with --ignored.
use dim_agent_runtime::{
    AgentError, QueryComparison, QueryFilter, QueryOperand, QueryOrder, QueryOrderKey, QueryOutput,
    QueryPage, QueryPick, QuerySelect, QuerySpec, SessionConfig, StoredEvent, TimelineKey,
    TimelineQueryDirection, TimelineReadScope, TimelineReadSegment, TimelineStore,
};
use dim_agent_types::{AgentEvent, DeltaData, EventKind, RecoverySnapshot};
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
        assert_eq!(store.read_page(&key, 0, 1, 3).await.unwrap().len(), 2);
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
        json!(pg.read(&key, 1..=5).await.unwrap()),
        json!(local.read(&key, 1..=5).await.unwrap())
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
    let first = event(1, 1, "old-id".into(), "durable before connection loss");
    drop_commit.store(true, Ordering::SeqCst);
    publish(pg.as_ref(), &key, std::slice::from_ref(&first))
        .await
        .unwrap();
    assert!(!drop_commit.load(Ordering::SeqCst));
    let second = event(2, 2, Uuid::now_v7().to_string(), "after reconnect");
    publish(pg.as_ref(), &key, std::slice::from_ref(&second))
        .await
        .unwrap();
    assert_eq!(
        json!(pg.read(&key, 1..=2).await.unwrap()),
        json!([first, second])
    );
    pg.rollback_session(&key.session_id).await.unwrap();
    pg.shutdown().await.unwrap();
    proxy.abort();
}
