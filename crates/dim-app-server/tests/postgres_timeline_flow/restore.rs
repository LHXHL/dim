use super::*;
use dim_agent_capabilities::{
    defaults,
    timeline_tree::{CreateLine, SessionTreeExt, never_cancelled, session_tree},
};
use dim_agent_runtime::{
    AgentBuilder, AgentConfig, BoxFuture, BranchDirectoryState, BranchOptions, PublishCallback,
    QueryResult, QueryValue, StoredBranch, TimelineStoreBinding, TimelineTrace,
    testing::MinimalHost,
};
use dim_agent_types::{
    BranchCreateAt, BranchCreateData, BranchCreateFailedData, BranchEndData, BranchEndedData,
    BranchStartData,
};
use std::sync::Mutex;

type PendingWrite = (Arc<PostgresTimelineStore>, Vec<StoredEvent>);

struct RestoreStore {
    store: Arc<dyn TimelineStore>,
    queries: AtomicUsize,
    largest: AtomicUsize,
    after_directory: Mutex<Option<PendingWrite>>,
}

impl RestoreStore {
    fn new(store: Arc<dyn TimelineStore>) -> Arc<Self> {
        Arc::new(Self {
            store,
            queries: AtomicUsize::default(),
            largest: AtomicUsize::default(),
            after_directory: Mutex::default(),
        })
    }
}

impl TimelineStore for RestoreStore {
    fn query<'a>(
        &'a self,
        scope: &'a TimelineReadScope,
        query: &'a QuerySpec,
        page: Option<&'a QueryPage>,
    ) -> BoxFuture<'a, dim_agent_runtime::Result<QueryResult>> {
        self.queries.fetch_add(1, Ordering::Relaxed);
        Box::pin(async move {
            let reply = self.store.query(scope, query, page).await?;
            if let QueryOutput::Rows { rows } = &reply.result {
                for field in rows.iter().flat_map(|r| &r.values) {
                    if let QueryValue::Value {
                        value: Value::String(s),
                    } = field
                    {
                        self.largest.fetch_max(s.len(), Ordering::Relaxed);
                    }
                }
            }
            if let QuerySelect::Fields { fields } = &query.select
                && fields.iter().any(|f| f == "data.endEvent")
                && fields.iter().any(|f| f == "position.branch_id")
            {
                let pending = self.after_directory.lock().unwrap().take();
                if let Some((writer, events)) = pending {
                    publish(
                        writer.as_ref(),
                        &key(&scope.key.session_id, "main"),
                        &events,
                    )
                    .await?;
                }
            }
            Ok(reply)
        })
    }
    fn create_session<'a>(
        &'a self,
        session_id: &'a str,
        config: &'a SessionConfig,
    ) -> BoxFuture<'a, dim_agent_runtime::Result<()>> {
        self.store.create_session(session_id, config)
    }
    fn rollback_session<'a>(
        &'a self,
        session_id: &'a str,
    ) -> BoxFuture<'a, dim_agent_runtime::Result<()>> {
        self.store.rollback_session(session_id)
    }
    fn release_session<'a>(
        &'a self,
        session_id: &'a str,
    ) -> BoxFuture<'a, dim_agent_runtime::Result<()>> {
        self.store.release_session(session_id)
    }
    fn session_config<'a>(
        &'a self,
        session_id: &'a str,
    ) -> BoxFuture<'a, dim_agent_runtime::Result<Option<SessionConfig>>> {
        self.store.session_config(session_id)
    }
    fn branches<'a>(
        &'a self,
        session_id: &'a str,
    ) -> BoxFuture<'a, dim_agent_runtime::Result<Vec<StoredBranch>>> {
        self.store.branches(session_id)
    }
    fn head<'a>(&'a self, key: &'a TimelineKey) -> BoxFuture<'a, dim_agent_runtime::Result<u64>> {
        self.store.head(key)
    }
    fn append(
        &self,
        key: TimelineKey,
        events: Vec<StoredEvent>,
        publish: PublishCallback,
    ) -> dim_agent_runtime::Result<()> {
        self.store.append(key, events, publish)
    }
    fn batch_end<'a>(
        &'a self,
        key: &'a TimelineKey,
        sequence: u64,
    ) -> BoxFuture<'a, dim_agent_runtime::Result<()>> {
        self.store.batch_end(key, sequence)
    }
    fn trace<'a>(
        &'a self,
        key: &'a TimelineKey,
        sequence: u64,
    ) -> BoxFuture<'a, dim_agent_runtime::Result<Option<TimelineTrace>>> {
        self.store.trace(key, sequence)
    }
}

fn key(id: &str, branch: &str) -> TimelineKey {
    TimelineKey {
        session_id: id.into(),
        branch_id: branch.into(),
    }
}

fn branch(i: u64) -> String {
    if i == 0 {
        "main".into()
    } else {
        format!("child-{i}")
    }
}

fn source() -> BranchSource {
    BranchSource::Host {
        operation_id: "restore".into(),
    }
}

fn start(parent: Option<String>, create_event: Option<u64>) -> EventKind {
    EventKind::BranchStart(BranchStartData {
        parent,
        create_event,
    })
}

fn create(child: u64, prompt: String, keyed: bool) -> EventKind {
    EventKind::BranchCreate(BranchCreateData {
        at: BranchCreateAt::Create {},
        branch: branch(child),
        prompt,
        title: None,
        replace: false,
        creation_key: keyed.then(|| branch(child)),
        source: source(),
    })
}

fn ended(child: u64, end_event: u64) -> EventKind {
    EventKind::BranchEnded(BranchEndedData {
        branch: branch(child),
        end_event,
        source: source(),
        ancestor: None,
    })
}

fn end() -> EventKind {
    EventKind::BranchEnd(BranchEndData {
        source: source(),
        ancestor: None,
        final_message: None,
    })
}

fn rows(from: u64, events: Vec<EventKind>) -> Vec<StoredEvent> {
    events
        .into_iter()
        .enumerate()
        .map(|(index, kind)| {
            let sequence = index as u64 + from;
            StoredEvent {
                event: Arc::new(AgentEvent {
                    id: Uuid::now_v7().to_string(),
                    sequence,
                    create_at: sequence,
                    tags: None,
                    parent_call_id: None,
                    kind,
                }),
                trace: None,
                batch_end: sequence,
            }
        })
        .collect()
}

async fn host(store: Arc<dyn TimelineStore>) -> MinimalHost {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::mock_hosts(&mut builder);
    defaults::install(&mut builder);
    builder.timeline_store(TimelineStoreBinding::new(store));
    MinimalHost::start(&builder).await.unwrap()
}

async fn seed(
    store: &dyn TimelineStore,
    chain: bool,
    count: u64,
    prompt: Option<&str>,
    keyed: bool,
) -> String {
    let id = Uuid::new_v4().to_string();
    store
        .create_session(&id, &SessionConfig::default())
        .await
        .unwrap();
    for i in 0..=count {
        let mut events = vec![start(
            (i > 0).then(|| branch(if chain { i - 1 } else { 0 })),
            (i > 0).then_some(if chain { 2 } else { 2 * i }),
        )];
        let last_child = match (chain, i) {
            (true, _) => (i + 1).min(count),
            (false, 0) => count,
            _ => 0,
        };
        for j in i + 1..=last_child {
            events.push(create(
                j,
                prompt.map_or_else(|| branch(j), String::from),
                keyed,
            ));
            events.push(ended(j, if chain && j < count { 4 } else { 2 }));
        }
        if i > 0 {
            events.push(end());
        }
        publish(store, &key(&id, &branch(i)), &rows(1, events))
            .await
            .unwrap();
    }
    id
}

async fn ended_branch_restore_counts(
    store: Arc<RestoreStore>,
    traffic: &Traffic,
    keyed_prompt: Option<&str>,
) {
    let mut counts = Vec::new();
    for (chain, count) in [
        (false, 10),
        (false, 80),
        (true, 10),
        (true, 80),
        (true, 501),
    ] {
        let id = seed(
            store.as_ref(),
            chain,
            count,
            keyed_prompt,
            keyed_prompt.is_some(),
        )
        .await;
        let agent = host(store.clone()).await;
        store.queries.store(0, Ordering::Relaxed);
        traffic.statements.store(0, Ordering::Relaxed);
        let session = agent
            .restore_session(id.clone(), Default::default())
            .await
            .unwrap();
        if count <= 80 {
            counts.push((
                store.queries.load(Ordering::Relaxed),
                traffic.statements.load(Ordering::Relaxed),
            ));
        }
        let directory = session.directory();
        assert_eq!(directory.len() as u64, count + 1);
        assert_eq!(directory[0].state, BranchDirectoryState::Open);
        for i in 1..=count {
            let entry = directory.iter().find(|e| e.info.id == branch(i)).unwrap();
            assert_eq!(entry.state, BranchDirectoryState::Ended);
            assert_eq!(
                entry.info.title.as_deref(),
                Some(keyed_prompt.unwrap_or(&branch(i)))
            );
            if keyed_prompt.is_some() {
                assert_eq!(entry.info.creation_key.as_ref(), Some(&branch(i)));
            }
            assert_eq!(entry.head, if chain && i < count { 4 } else { 2 });
            assert_eq!(entry.end_event, Some(entry.head));
        }
        if let Some(prompt) = keyed_prompt {
            assert_first_retry(&session, prompt).await;
        }
        agent.close().await.unwrap();
        store.rollback_session(&id).await.unwrap();
    }
    eprintln!(
        "restore counts (keyed={}): {counts:?}",
        keyed_prompt.is_some()
    );
    assert_eq!(counts, [counts[0]; 4]);
}

#[tokio::test]
async fn sqlite_batches_ended_branch_restore() {
    let home = tempfile::tempdir().unwrap();
    let db = SqliteStorage::open(home.path().join("restore.sqlite")).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    ended_branch_restore_counts(RestoreStore::new(store.clone()), &Traffic::default(), None).await;
    store.close().await.unwrap();
    db.close().await.unwrap();
}

#[tokio::test]
#[ignore = "requires a disposable loopback PostgreSQL database with sslmode=disable"]
async fn postgres_batches_ended_branch_restore() {
    let traffic = Arc::new(Traffic::default());
    let (url, proxy) = postgres_proxy(Arc::default(), traffic.clone()).await;
    let db = PostgresStorage::open(url.as_str()).await.unwrap();
    let store = PostgresTimelineStore::new(db);
    let observed = RestoreStore::new(store.clone());
    ended_branch_restore_counts(observed.clone(), &traffic, None).await;
    ended_branch_restore_counts(observed, &traffic, Some("hello\0world")).await;
    store.shutdown().await.unwrap();
    proxy.abort();
}

async fn check_large_prompts(
    store: Arc<RestoreStore>,
    traffic: &Traffic,
    chain: bool,
    prompt: &str,
) {
    let id = seed(store.as_ref(), chain, 16, Some(prompt), false).await;
    let agent = host(store.clone()).await;
    traffic.bytes.store(0, Ordering::Relaxed);
    let session = agent
        .restore_session(id.clone(), Default::default())
        .await
        .unwrap();
    assert_eq!(session.directory().len(), 17);
    let bytes = traffic.bytes.load(Ordering::Relaxed);
    let largest = store.largest.load(Ordering::Relaxed);
    eprintln!("chain={chain}, restore reply bytes {bytes}, largest field {largest}");
    assert!(bytes < 256 * 1024, "{bytes} bytes from PostgreSQL");
    assert!(largest < 1024, "{largest} byte field");
    agent.close().await.unwrap();
    store.rollback_session(&id).await.unwrap();
}

#[tokio::test]
async fn sqlite_skips_large_unkeyed_prompts() {
    let home = tempfile::tempdir().unwrap();
    let db = SqliteStorage::open(home.path().join("large.sqlite")).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    check_large_prompts(
        RestoreStore::new(store.clone()),
        &Traffic::default(),
        true,
        &("x".repeat(1 << 20) + " creation_key"),
    )
    .await;
    store.close().await.unwrap();
    db.close().await.unwrap();
}

#[tokio::test]
#[ignore = "requires a disposable loopback PostgreSQL database with sslmode=disable"]
async fn postgres_skips_large_unkeyed_prompts() {
    let traffic = Arc::new(Traffic::default());
    let (url, proxy) = postgres_proxy(Arc::default(), traffic.clone()).await;
    let store = PostgresTimelineStore::new(PostgresStorage::open(url.as_str()).await.unwrap());
    for (letter, suffix) in [
        ("x", " creation_key"),
        ("x", ""),
        ("A", ""),
        ("x", r#" "creation_key":"#),
    ] {
        let prompt = letter.repeat(1 << 20) + suffix;
        for chain in [true, false] {
            check_large_prompts(RestoreStore::new(store.clone()), &traffic, chain, &prompt).await;
        }
    }
    store.shutdown().await.unwrap();
    proxy.abort();
}

async fn assert_first_retry(session: &dim_agent_runtime::Session, prompt: &str) {
    let retry = CreateLine {
        parent: "main".into(),
        at: 2,
        creation_key: Some(branch(1)),
        open: None,
        options: BranchOptions {
            prompt: prompt.into(),
            source: source(),
            title: None,
        },
    };
    let first = session_tree(session)
        .unwrap()
        .create(retry, never_cancelled())
        .await
        .unwrap();
    assert_eq!(first, branch(1));
}

async fn retry_first(store: Arc<dyn TimelineStore>, id: String, count: u64) {
    let agent = host(store.clone()).await;
    let session = agent
        .restore_session(id.clone(), Default::default())
        .await
        .unwrap();
    assert_eq!(session.directory().len() as u64, count + 1);
    assert_first_retry(&session, &branch(1)).await;
    agent.close().await.unwrap();
    store.rollback_session(&id).await.unwrap();
}

#[tokio::test]
async fn sqlite_isolates_a_corrupt_creation() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("creation.sqlite");
    let db = SqliteStorage::open(path.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    let id = seed(store.as_ref(), true, 2, None, true).await;
    let connection = rusqlite::Connection::open(&path).unwrap();
    assert_eq!(connection.execute(
        r#"UPDATE timeline_events SET body=replace(body,'"prompt":"child-2"','"prompt":1e999')
           WHERE branch_id='child-1' AND kind='branch/create'
             AND instr(body,'"prompt":"child-2"')>0"#, []).unwrap(),1);
    retry_first(store.clone(), id, 2).await;
    store.close().await.unwrap();
    db.close().await.unwrap();
}

fn postgres_url() -> String {
    std::fs::read_to_string(std::env::var_os("DIM_TEST_POSTGRES_URL_FILE").unwrap())
        .unwrap()
        .trim()
        .to_owned()
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn postgres_isolates_a_corrupt_creation_on_any_page() {
    let url = postgres_url();
    let (client, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let store = PostgresTimelineStore::new(PostgresStorage::open(&url).await.unwrap());
    for count in [270, 2] {
        let id = seed(store.as_ref(), true, count, None, true).await;
        let parent = if count == 2 { branch(1) } else { branch(99) };
        assert_eq!(
            client
                .execute(
                    r#"UPDATE timeline_payloads SET body=convert_to(
                   (convert_from(body,'UTF8')::jsonb #- '{data,branch}')::text,'UTF8')
               WHERE session_id=$1 AND branch_id=$2 AND sequence=2
                 AND (convert_from(body,'UTF8')::jsonb->'data') ? 'branch'"#,
                    &[&id, &parent]
                )
                .await
                .unwrap(),
            1
        );
        retry_first(store.clone(), id, count).await;
    }
    let id = seed(store.as_ref(), true, 2, None, true).await;
    assert_eq!(
        client
            .execute(
                r#"UPDATE timeline_payloads SET body=convert_to(
            jsonb_set(convert_from(body,'UTF8')::jsonb #- '{data,creation_key}',
                      '{data,source,creation_key}', '"nested"')::text,'UTF8')
            WHERE session_id=$1 AND branch_id='child-1' AND sequence=2"#,
                &[&id]
            )
            .await
            .unwrap(),
        1
    );
    let agent = host(store.clone()).await;
    let session = agent
        .restore_session(id.clone(), Default::default())
        .await
        .unwrap();
    let directory = session.directory();
    let child = directory.iter().find(|e| e.info.id == branch(2)).unwrap();
    assert_eq!(child.info.creation_key, None);
    assert_first_retry(&session, &branch(1)).await;
    agent.close().await.unwrap();
    store.rollback_session(&id).await.unwrap();
    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn sqlite_decodes_only_the_latest_end() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("ends.sqlite");
    let db = SqliteStorage::open(path.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    let id = seed(store.as_ref(), true, 2, None, false).await;
    let parent = key(&id, "child-1");
    publish(store.as_ref(), &parent, &rows(5, vec![ended(2, 2)]))
        .await
        .unwrap();
    let connection = rusqlite::Connection::open(path).unwrap();
    for sequence in [3, 5] {
        assert_eq!(connection.execute(
            "UPDATE timeline_events SET body=json_remove(body,'$.record.event.data.endEvent')
             WHERE branch_id='child-1' AND sequence=?1
               AND json_type(body,'$.record.event.data.endEvent')='integer'",[sequence]).unwrap(),1);
        let agent = host(store.clone()).await;
        let result = agent.restore_session(id.clone(), Default::default()).await;
        if sequence == 3 {
            let session = result.unwrap();
            assert_eq!(
                session
                    .directory()
                    .iter()
                    .find(|entry| entry.info.id == branch(2))
                    .unwrap()
                    .end_event,
                Some(2)
            );
        } else {
            assert!(matches!(result,Err(AgentError::Storage(message))
                if message.contains("endEvent") && message.contains("child-2")));
        }
        agent.close().await.unwrap();
    }
    store.close().await.unwrap();
    db.close().await.unwrap();
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn postgres_rechecks_terminals_committed_after_the_directory_read() {
    let url = postgres_url();
    let store = PostgresTimelineStore::new(PostgresStorage::open(&url).await.unwrap());
    let writer = PostgresTimelineStore::new(PostgresStorage::open(&url).await.unwrap());
    let id = Uuid::new_v4().to_string();
    store
        .create_session(&id, &SessionConfig::default())
        .await
        .unwrap();
    let main = key(&id, "main");
    publish(
        store.as_ref(),
        &main,
        &rows(
            1,
            vec![
                start(None, None),
                create(1, branch(1), false),
                create(2, branch(2), false),
            ],
        ),
    )
    .await
    .unwrap();
    publish(
        store.as_ref(),
        &key(&id, "child-1"),
        &rows(1, vec![start(Some("main".into()), Some(2)), end()]),
    )
    .await
    .unwrap();
    let observed = RestoreStore::new(store.clone());
    let failed = EventKind::BranchCreateFailed(BranchCreateFailedData::Failed {
        branch: branch(2),
        create_event: 3,
        error: "interrupted".into(),
    });
    *observed.after_directory.lock().unwrap() =
        Some((writer.clone(), rows(4, vec![ended(1, 2), failed])));
    let agent = host(observed.clone()).await;
    let session = agent
        .restore_session(id.clone(), Default::default())
        .await
        .unwrap();
    assert!(observed.after_directory.lock().unwrap().is_none());
    assert_eq!(session.directory().len(), 2);
    agent.close().await.unwrap();
    let (client, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let counts = client
        .query_one(
            "SELECT count(*) FILTER (WHERE kind='branch/ended'),
        count(*) FILTER (WHERE kind='branch/create-failed') FROM timeline_events
        WHERE session_id=$1 AND branch_id='main'",
            &[&id],
        )
        .await
        .unwrap();
    assert_eq!((counts.get::<_, i64>(0), counts.get::<_, i64>(1)), (1, 1));
    store.rollback_session(&id).await.unwrap();
    writer.shutdown().await.unwrap();
    store.shutdown().await.unwrap();
}
