use super::*;
use dim_agent_runtime::testing::store_records;
use dim_app_server::storage::migrate_store;

#[tokio::test]
async fn a_fork_of_an_upgraded_store_keeps_whitespaced_references_and_trace_content() {
    let database = Database::new();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    store
        .create_session("source", &SessionConfig::default())
        .await
        .unwrap();
    let mut pinned = record(
        1,
        EventKind::InputMessage(InputMessageData::text("pin this", None)),
    );
    pinned.batch_end = 1;
    let first = model_call(2, vec![Message::text(Role::User, "first")]);
    let mut traced = model_call(3, vec![Message::text(Role::User, "second")]);
    let EventKind::ModelCall(data) = &traced.event.kind else {
        unreachable!()
    };
    let mut trace_data = data.clone();
    trace_data.request = Arc::new(ModelRequest::new(
        "mock",
        "test",
        vec![Message::text(Role::User, "only in the trace")],
    ));
    traced.trace = Some(TimelineTrace {
        event_id: traced.event.id.clone(),
        original: EventDraft::new(EventKind::ModelCall(trace_data.clone())),
        steps: vec![TraceStep {
            handler: "before".into(),
            result: Some(EventDraft::new(EventKind::ModelCall(trace_data))),
        }],
    });
    for event in [pinned, first, traced] {
        append(&store, key("source", "main"), vec![event])
            .await
            .unwrap();
    }
    store.close().await.unwrap();
    db.close().await.unwrap();

    {
        let connection = Connection::open(&database.0).unwrap();
        downgrade_v62_to_v61(&connection);
        connection
            .execute(
                "UPDATE timeline_events SET body=replace(body, '\"refs\":{', '\"refs\": {') \
                 WHERE instr(body, '\"refs\":{')>0",
                [],
            )
            .unwrap();
        let whitespaced: i64 = connection
            .query_row(
                "SELECT count(*) FROM timeline_events WHERE instr(body, '\"refs\": {')>0",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(whitespaced >= 2, "{whitespaced} rows must carry spacing");
    }
    let migrated = migrate_store(database.0.clone()).unwrap();
    assert_eq!(migrated.from, 61);
    assert_eq!(migrated.to, STORE_FORMAT);

    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    let config = store.session_config_text("source").await.unwrap().unwrap();
    store
        .fork_session("source", "fork", 3, &config)
        .await
        .unwrap();
    let column = |sql: &str| -> Vec<String> {
        let connection = Connection::open(&database.0).unwrap();
        connection
            .prepare(sql)
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    };
    let trace_content = column(
        "SELECT body FROM timeline_content WHERE session_id='fork' AND kind='node' ORDER BY 1",
    );
    assert!(
        trace_content
            .iter()
            .any(|body| body.contains("only in the trace")),
        "the fork must keep the before trace's content reference: {trace_content:?}"
    );
    assert_eq!(
        column(
            "SELECT kind || ':' || body FROM timeline_content WHERE session_id='fork' ORDER BY 1"
        ),
        column(
            "SELECT kind || ':' || body FROM timeline_content WHERE session_id='source' ORDER BY 1"
        ),
        "every reference an upgraded body names must reach the fork"
    );
    assert_eq!(
        store_records(store.as_ref(), &key("fork", "main"), 1..=3)
            .await
            .unwrap()
            .iter()
            .map(|record| (
                record.event.clone(),
                serde_json::to_value(&record.trace).unwrap()
            ))
            .collect::<Vec<_>>(),
        store_records(store.as_ref(), &key("source", "main"), 1..=3)
            .await
            .unwrap()
            .iter()
            .map(|record| (
                record.event.clone(),
                serde_json::to_value(&record.trace).unwrap()
            ))
            .collect::<Vec<_>>(),
        "reading the fork back must equal the source"
    );
    store.close().await.unwrap();
    db.close().await.unwrap();
}
