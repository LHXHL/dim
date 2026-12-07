use super::*;
use dim_app_server::storage::sqlite_memory;
use serde_json::json;

#[path = "../../tests/fixtures/timeline_identity.rs"]
mod identity;

const SESSIONS: u64 = 100;
const STEPS: u64 = 3;
const EPOCH_MS: u64 = 1_700_000_000_000;

/// The same schedule and payloads generate both the input and the reopen oracle.
fn session_events(index: u64) -> Vec<StoredEvent> {
    let mut events = Vec::new();
    let mut messages = Vec::new();
    for step in 0..STEPS {
        let first = events.len() as u64 + 1;
        let id = |n| format!("legacy:{index}:{n}");
        let turn = format!("turn-{step}");
        let request = format!("request-{step}");
        let input = format!("session {index}, step {step}");
        messages.push(Message::text(Role::User, &input));
        let model = Arc::new(ModelRequest::new("offline", "fixture", messages.clone()));
        let mut push = |kind| {
            let sequence = events.len() as u64 + 1;
            events.push(StoredEvent {
                event: Arc::new(AgentEvent {
                    id: id(sequence),
                    sequence,
                    create_at: EPOCH_MS + index * 60 + step * 6000 + (sequence - first) * 8,
                    tags: None,
                    parent_call_id: None,
                    kind,
                }),
                batch_end: sequence,
                trace: None,
            });
            sequence
        };
        push(EventKind::InputMessage(InputMessageData::text(input, None)));
        push(EventKind::InputConsumed(InputConsumedData {
            input_id: id(first),
        }));
        push(EventKind::ContextPrepare(ContextPrepareData {
            turn_id: turn.clone(),
            request_id: request.clone(),
            through: first + 1,
            request: model.clone(),
            configuration: None,
            prompt: None,
            recovery: None,
            failure_chain: None,
        }));
        push(EventKind::ModelCall(ModelCallData {
            turn_id: turn.clone(),
            request_id: request.clone(),
            request: model,
            configuration: None,
            prompt: None,
            failure_chain: None,
        }));
        for delta in 0..8 {
            push(EventKind::Thinking(DeltaData {
                turn_id: turn.clone(),
                request_id: request.clone(),
                delta: format!("{index}-{step}-{delta} {}", "thinking ".repeat(21)),
            }));
        }
        let call = ToolCall {
            id: format!("call-{index}-{step}"),
            name: "fixture".into(),
            input: serde_json::from_value(
                json!({"page":step,"text":"synthetic input ".repeat(100)}),
            )
            .unwrap(),
        };
        push(EventKind::ToolUse(ToolUseData {
            turn_id: turn.clone(),
            request_id: request.clone(),
            call: call.clone(),
        }));
        let dispatched = push(EventKind::ToolCall(ToolCallData {
            turn_id: turn.clone(),
            request_id: request.clone(),
            calls: vec![call.clone()],
        }));
        let text = format!("{index}/{step} {}", "synthetic result ".repeat(420));
        push(EventKind::ToolResult(ToolResultData {
            turn_id: turn,
            request_id: request,
            call_event_id: Some(id(dispatched)),
            results: vec![ToolCallResult {
                call_id: call.id,
                result: ToolResult::text(&text),
            }],
        }));
        messages.push(Message::text(Role::Assistant, text));
        // Prepare and call publish atomically; the trace names its original opaque event ID.
        let prepare = &mut events[first as usize + 1];
        prepare.batch_end += 1;
        prepare.trace = Some(TimelineTrace {
            event_id: prepare.event.id.clone(),
            original: EventDraft::new(prepare.event.kind.clone()),
            steps: vec![],
        });
    }
    events
}

pub(super) async fn run() -> std::result::Result<(), Error> {
    durable_vfs::install_read_tracking();
    let path = directory("replay").join("dimcode.sqlite");
    let db = SqliteStorage::open(path.clone())?;
    let store = SqliteTimelineStore::new(db.clone());
    for index in 0..SESSIONS {
        store
            .create_session(&format!("replay-{index}"), &SessionConfig::default())
            .await?;
    }
    let page_size: u32 =
        Connection::open(&path)?.query_row("PRAGMA page_size", [], |r| r.get(0))?;
    durable_vfs::reset_measurement();
    durable_vfs::track_wal_pages(page_size);
    store.take_round_deadlines();
    let started = tokio::time::Instant::now();
    let mut sessions = tokio::task::JoinSet::new();
    for index in 0..SESSIONS {
        let store = store.clone();
        sessions.spawn(async move {
            let session = format!("replay-{index}");
            let mut records = session_events(index).into_iter();
            while let Some(event) = records.next() {
                let at = event.event.create_at - EPOCH_MS;
                let more = (event.batch_end - event.event.sequence) as usize;
                let mut batch = vec![event];
                batch.extend(records.by_ref().take(more));
                tokio::time::sleep_until(started + Duration::from_millis(at)).await;
                committed(&store, &session, batch).await?;
            }
            Ok::<_, Error>(())
        });
    }
    while let Some(done) = sessions.join_next().await {
        done??;
    }
    let seconds = started.elapsed().as_secs_f64();
    let rounds = store.take_round_deadlines().len();
    let wal = durable_vfs::measurement();
    let pages = durable_vfs::wal_page_writes();
    store.close().await?;
    db.close().await?;
    let verified = check_events(&path).await?;
    let copy_seconds = copy_sessions(&path).await?;
    let connection =
        Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let format: u32 =
        connection.query_row("SELECT version FROM agent_store_format", [], |r| r.get(0))?;
    let mut sizes = std::collections::BTreeMap::new();
    for row in connection
        .prepare("SELECT name, sum(pgsize) FROM dbstat GROUP BY name")?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
    {
        let (name, bytes) = row?;
        sizes.insert(name, bytes);
    }
    let mut cpu = Duration::ZERO;
    let mut timed_rows = 0;
    let mut parsed_bytes = 0;
    let mut stmt = connection.prepare("SELECT body FROM timeline_events")?;
    let mut rows = stmt.query([])?;
    let mut physical_rows = 0;
    while let Some(row) = rows.next()? {
        let body = row.get_ref(0)?.as_str()?;
        parsed_bytes += body.len();
        let start = durable_vfs::thread_cpu();
        let value = serde_json::from_str::<serde_json::Value>(body)?;
        std::hint::black_box(&value);
        if let Some(elapsed) = start.zip(durable_vfs::thread_cpu()).map(|(a, b)| b - a) {
            cpu += elapsed;
            timed_rows += 1;
        }
        physical_rows += 1;
    }
    println!(
        "{}",
        json!({
            "scenario": "replay", "format": format, "sessions": SESSIONS, "steps": SESSIONS * STEPS,
            "verified": verified, "copySeconds": copy_seconds, "physicalRows": physical_rows, "writeSeconds": seconds,
            "writeRounds": rounds, "walBytes": wal.wal_bytes, "walBytesPerSecond": wal.wal_bytes as f64 / seconds,
            "pageSize": page_size, "walPageWrites": pages, "walPagesPerRound": pages as f64 / rounds as f64,
            "jsonParseBytes": parsed_bytes,
            "jsonParseCpuMs": (physical_rows == timed_rows).then_some(cpu.as_secs_f64() * 1000.),
            "databaseBytes": std::fs::metadata(&path)?.len(), "btreeBytes": sizes,
            "database": path, "debugAssertions": cfg!(debug_assertions)
        })
    );
    Ok(())
}

/// Isolate the existing public decode/write cost ahead of a format conversion decision.
async fn copy_sessions(source: &Path) -> std::result::Result<f64, Error> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("copy.sqlite");
    let source_db = SqliteStorage::open(source.to_owned())?;
    let source_store = SqliteTimelineStore::new(source_db.clone());
    let dest_db = SqliteStorage::open(path.clone())?;
    let dest_store = SqliteTimelineStore::new(dest_db.clone());
    let start = Instant::now();
    for index in 0..SESSIONS {
        let session = format!("replay-{index}");
        let key = key(&session);
        let head = source_store.head(&key).await?;
        let events =
            dim_agent_runtime::testing::store_records(source_store.as_ref(), &key, 1..=head)
                .await?;
        dest_store
            .create_session(&session, &SessionConfig::default())
            .await?;
        committed(&dest_store, &session, events).await?;
    }
    dest_store.close().await?;
    dest_db.close().await?;
    let seconds = start.elapsed().as_secs_f64();
    source_store.close().await?;
    source_db.close().await?;
    check_events(&path).await?;
    Ok(seconds)
}

async fn check_events(path: &Path) -> std::result::Result<serde_json::Value, Error> {
    let db = SqliteStorage::open(path.to_owned())?;
    let store = SqliteTimelineStore::new(db.clone());
    durable_vfs::take_read_bytes();
    let mut count = 0;
    let mut rust_peak = 0;
    let mut sqlite_peak = 0;
    for index in 0..SESSIONS {
        let expected = session_events(index);
        let key = key(&format!("replay-{index}"));
        let head = store.head(&key).await?;
        assert_eq!(head, expected.len() as u64);
        let live = allocation::live();
        allocation::reset_peak();
        let (base, _) = sqlite_memory(true);
        let actual =
            dim_agent_runtime::testing::store_events(store.as_ref(), &key, 1..=head).await?;
        rust_peak = rust_peak.max(allocation::peak().saturating_sub(live));
        sqlite_peak = sqlite_peak.max(sqlite_memory(false).1 - base);
        assert_eq!(actual.len(), expected.len());
        for (got, want) in actual.iter().zip(expected.iter()) {
            assert_eq!(got.as_ref(), want.event.as_ref());
        }
        count += actual.len();
    }
    let reads = durable_vfs::take_read_bytes();
    // Traces and batch ends are separate store facts after #2622 removed the
    // single full-record range read; verify them outside the measured window.
    for index in 0..SESSIONS {
        let expected = session_events(index);
        let key = key(&format!("replay-{index}"));
        for want in &expected {
            assert_eq!(
                serde_json::to_value(store.trace(&key, want.event.sequence).await?)?,
                serde_json::to_value(&want.trace)?
            );
            assert_eq!(
                store.batch_end_at(&key, want.event.sequence).await?,
                want.batch_end
            );
        }
    }
    store.close().await?;
    db.close().await?;
    Ok(
        json!({"logicalEvents":count, "readBytes":reads, "rustPeakAdditionalBytes":rust_peak, "sqlitePeakAdditionalBytes":sqlite_peak}),
    )
}

pub(super) async fn verify_sample(source: PathBuf) -> std::result::Result<(), Error> {
    durable_vfs::install_read_tracking();
    let tmp = tempfile::tempdir()?;
    let copy = tmp.path().join("dimcode.sqlite");
    Connection::open_with_flags(source, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?.backup(
        rusqlite::MAIN_DB,
        &copy,
        rusqlite::backup::NO_PROGRESS,
    )?;
    println!("{}", check_events(&copy).await?);
    Ok(())
}

pub(super) async fn identity_reads() -> std::result::Result<(), Error> {
    durable_vfs::install_read_tracking();
    let path = directory("identity-reads").join("dimcode.sqlite");
    let db = SqliteStorage::open(path.clone())?;
    let store = SqliteTimelineStore::new(db.clone());
    let events = identity::events();
    let scope = identity::scope("identity", events.len() as u64);
    store
        .create_session("identity", &SessionConfig::default())
        .await?;
    committed(&store, "identity", events).await?;
    store.close().await?;
    db.close().await?;
    for target in ["line-wanted", "absent-line"] {
        for (name, mut query, page) in identity::queries(target) {
            let mut baseline = None;
            for hint in [true, false] {
                if !hint {
                    identity::without_hint(&mut query);
                }
                let db = SqliteStorage::open(path.clone())?;
                let store = SqliteTimelineStore::new(db.clone());
                durable_vfs::take_read_bytes();
                let start = Instant::now();
                let hits = store.query(&scope, &query, Some(&page)).await?;
                let millis = start.elapsed().as_secs_f64() * 1000.;
                let bytes = durable_vfs::take_read_bytes();
                let result = serde_json::to_value(&hits)?;
                if let Some(expected) = &baseline {
                    assert_eq!(&result, expected, "{name} {target}");
                } else {
                    baseline = Some(result);
                }
                let QueryOutput::Rows { rows } = hits.result else {
                    unreachable!()
                };
                assert_eq!(rows.len(), usize::from(target == "line-wanted"));
                println!(
                    "{}",
                    json!({"scenario":"identity-reads","name":name,"target":target,"hint":hint,"hits":rows.len(),"readBytes":bytes,"elapsedMs":millis})
                );
                store.close().await?;
                db.close().await?;
            }
            // Compare a cold full read followed by the reference interpreter's exact filter.
            let db = SqliteStorage::open(path.clone())?;
            let store = SqliteTimelineStore::new(db.clone());
            let oracle = MemoryTimelineStore::default();
            oracle
                .create_session("identity", &SessionConfig::default())
                .await?;
            durable_vfs::take_read_bytes();
            let start = Instant::now();
            let rows = dim_agent_runtime::testing::store_records(
                store.as_ref(),
                &scope.key,
                1..=scope.through,
            )
            .await?;
            oracle.append(scope.key.clone(), rows, Box::new(|r| r.unwrap()))?;
            let hits = oracle.query(&scope, &query, Some(&page)).await?;
            let millis = start.elapsed().as_secs_f64() * 1000.;
            let bytes = durable_vfs::take_read_bytes();
            assert_eq!(serde_json::to_value(hits)?, baseline.unwrap());
            println!(
                "{}",
                json!({"scenario":"application-filter", "name":name, "target":target, "elapsedMs":millis, "readBytes":bytes})
            );
            store.close().await?;
            db.close().await?;
        }
    }
    Ok(())
}
