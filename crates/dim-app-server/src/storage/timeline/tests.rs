use super::*;

#[cfg(test)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_waits_for_a_copy_whose_waiter_was_aborted() {
    let directory = std::env::temp_dir().join(format!("dim-copy-close-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).unwrap();
    let db = SqliteStorage::open(directory.join("dimcode.sqlite")).unwrap();
    let (entered, ready) = tokio::sync::oneshot::channel();
    let (release, blocked) = std::sync::mpsc::channel();
    let copying = {
        let db = db.clone();
        tokio::spawn(async move {
            db.run_copy(move |connection| {
                let _ = entered.send(());
                blocked
                    .recv_timeout(Duration::from_secs(10))
                    .expect("the copy is released");
                connection
                    .execute_batch("PRAGMA user_version = 77")
                    .map_err(error)
            })
            .await
        })
    };
    ready.await.unwrap();
    copying.abort();
    let _ = copying.await;
    let closing = {
        let db = db.clone();
        tokio::spawn(async move { db.close().await })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !closing.is_finished(),
        "close returned while the aborted copy was still running"
    );
    release.send(()).unwrap();
    closing.await.unwrap().unwrap();
    let connection = Connection::open(directory.join("dimcode.sqlite")).unwrap();
    let version: i64 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, 77, "the copy committed before close returned");
    drop(connection);
    std::fs::remove_dir_all(directory).unwrap();
}

#[cfg(test)]
#[tokio::test]
async fn a_read_sees_the_last_commit_while_a_write_transaction_is_open() {
    let directory =
        std::env::temp_dir().join(format!("dim-read-snapshot-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).unwrap();
    let db = SqliteStorage::open(directory.join("dimcode.sqlite")).unwrap();
    db.run(|connection| {
        connection
            .execute(
                "INSERT INTO settings_documents (source, version, document, imported_revision) \
                 VALUES ('user/test', 1, 'before', 'revision')",
                [],
            )
            .map_err(error)?;
        Ok(())
    })
    .await
    .unwrap();
    let (entered, ready) = tokio::sync::oneshot::channel();
    let (release, blocked) = std::sync::mpsc::channel();
    let writing = {
        let db = db.clone();
        tokio::spawn(async move {
            db.run(move |connection| {
                connection.execute_batch("BEGIN IMMEDIATE").map_err(error)?;
                connection
                    .execute(
                        "UPDATE settings_documents SET document='after' WHERE source='user/test'",
                        [],
                    )
                    .map_err(error)?;
                let _ = entered.send(());
                blocked
                    .recv_timeout(Duration::from_secs(10))
                    .expect("the write transaction is released");
                connection.execute_batch("COMMIT").map_err(error)
            })
            .await
        })
    };
    ready.await.unwrap();
    let document: String = db
        .run_read(|connection| {
            connection
                .query_row(
                    "SELECT document FROM settings_documents WHERE source='user/test'",
                    [],
                    |row| row.get(0),
                )
                .map_err(error)
        })
        .await
        .unwrap();
    assert_eq!(
        document, "before",
        "a read sees the last commit, not the open transaction"
    );
    release.send(()).unwrap();
    writing.await.unwrap().unwrap();
    let document: String = db
        .run_read(|connection| {
            connection
                .query_row(
                    "SELECT document FROM settings_documents WHERE source='user/test'",
                    [],
                    |row| row.get(0),
                )
                .map_err(error)
        })
        .await
        .unwrap();
    assert_eq!(document, "after");
    db.close().await.unwrap();
    std::fs::remove_dir_all(directory).unwrap();
}

#[cfg(test)]
#[tokio::test]
async fn storage_panic_flow_preserves_connection_and_settles_accepted_batches() {
    use dim_agent_runtime::{Timeline, core::close_timeline};
    use dim_agent_types::{EventDraft, InputMessageData};
    struct CallbackResource {
        store: Arc<SqliteTimelineStore>,
        released: Arc<std::sync::atomic::AtomicBool>,
    }
    impl Drop for CallbackResource {
        fn drop(&mut self) {
            self.released.store(
                self.store.admission.try_lock().is_ok(),
                std::sync::atomic::Ordering::SeqCst,
            );
        }
    }
    tokio::time::timeout(Duration::from_secs(10), async {
        let directory = std::env::temp_dir().join(format!("dim-storage-panic-{}", uuid::Uuid::new_v4()));
        let db = SqliteStorage::open(directory.join("dimcode.sqlite")).unwrap();
        let failed = db.run::<()>(|connection| {
            connection.execute_batch("BEGIN IMMEDIATE; INSERT INTO settings_documents VALUES ('panic',1,'{}','test')").unwrap();
            panic!("injected SQLite operation panic");
        }).await;
        assert!(matches!(failed, Err(AgentError::Storage(message)) if message.contains("SQLite operation panicked: injected SQLite operation panic")));
        assert_eq!(db.run(|connection| connection.query_row("SELECT count(*) FROM settings_documents", [], |row| row.get::<_, i64>(0)).map_err(error)).await.unwrap(), 0);
        let store = SqliteTimelineStore::new(db.clone());
        for session in ["healthy", "prepare", "write", "rollback"] {
            store.create_session(session, &SessionConfig::default()).await.unwrap();
        }
        let key = |session: &str| TimelineKey { session_id: session.into(), branch_id: "main".into() };
        let record = |sequence| StoredEvent {
            event: Arc::new(AgentEvent {
                id: uuid::Uuid::new_v4().to_string(),
                sequence,
                create_at: dim_agent_runtime::core::unix_millis(),
                tags: None,
                parent_call_id: None,
                kind: EventKind::InputMessage(InputMessageData::text("saved", None)),
            }),
            trace: None,
            batch_end: sequence,
        };
        store.append(key("healthy"), vec![record(1)], Box::new(|result| {
            result.unwrap();
            panic!("injected publication callback panic");
        })).unwrap();
        let (published, publication) = tokio::sync::oneshot::channel();
        store.append(key("healthy"), vec![record(2)], Box::new(move |result| { let _ = published.send(result); })).unwrap();
        publication.await.unwrap().unwrap();
        assert_eq!(store.head(&key("healthy")).await.unwrap(), 2);

        for (index, phase) in ["prepare", "write"].into_iter().enumerate() {
            let (failed, failure) = tokio::sync::oneshot::channel();
            let (healthy, publication) = tokio::sync::oneshot::channel();
            let fault: fn(&str) = if phase == "prepare" {
                |phase| { if phase == "prepare" { panic!("injected preparation panic"); } }
            } else {
                |phase| { if phase == "write" { panic!("injected transaction panic"); } }
            };
            {
                let _connection = db.connection.lock().unwrap();
                let (done, _) = tokio::sync::oneshot::channel();
                let admission = store.admission.lock().unwrap();
                admission.sender.send(Command::Rollback { session_id: "barrier".into(), done, fault: None }).unwrap();
                admission.sender.send(Command::Append(Pending {
                    batch: TimelineBatch {
                        key: key(phase),
                        events: vec![record(1)],
                        fault: Some(fault),
                    },
                    publish: Some(Box::new(move |result| { let _ = failed.send(result); })),
                })).unwrap();
                drop(admission);
                store.append(key("healthy"), vec![record(index as u64 + 3)], Box::new(move |result| { let _ = healthy.send(result); })).unwrap();
            }
            let failure = failure.await.unwrap().unwrap_err();
            assert!(matches!(failure, AgentError::Storage(message) if message.contains("injected") && message.contains("panic")));
            publication.await.unwrap().unwrap();
            assert_eq!(store.head(&key(phase)).await.unwrap(), 0, "a panicking write must leave no durable prefix");
            assert_eq!(store.head(&key("healthy")).await.unwrap(), index as u64 + 3);
            let (unexpected, unaccepted) = tokio::sync::oneshot::channel();
            let callback = Box::new(move |_| {
                let _ = unexpected.send(());
            });
            assert!(store.append(key(phase), vec![record(1)], callback).is_err());
            assert!(unaccepted.await.is_err(), "a rejected append must not invoke its callback");
        }
        let (done, rollback) = tokio::sync::oneshot::channel();
        store.admission.lock().unwrap().sender.send(Command::Rollback {
            session_id: "rollback".into(), done,
            fault: Some(|| panic!("injected rollback panic")),
        }).unwrap();
        assert!(matches!(rollback.await.unwrap(), Err(AgentError::Storage(message)) if message.contains("injected rollback panic")));
        assert!(store.session_config("rollback").await.unwrap().is_some());
        let (recovered, publication) = tokio::sync::oneshot::channel();
        store.append(key("rollback"), vec![record(1)], Box::new(move |result| { let _ = recovered.send(result); })).unwrap();
        publication.await.unwrap().unwrap();
        store.rollback_session("rollback").await.unwrap();
        assert!(store.session_config("rollback").await.unwrap().is_none());
        let (healthy, publication) = tokio::sync::oneshot::channel();
        store.append(key("healthy"), vec![record(5)], Box::new(move |result| { let _ = healthy.send(result); })).unwrap();
        publication.await.unwrap().unwrap();
        assert_eq!(store.head(&key("healthy")).await.unwrap(), 5);
        let poisoned = store.clone();
        assert!(thread::spawn(move || {
            let _admission = poisoned.admission.lock().unwrap();
            panic!("injected admission panic");
        }).join().is_err());
        store.release_session("healthy").await.unwrap();
        assert_eq!(store.head(&key("healthy")).await.unwrap(), 5);
        store.close().await.unwrap();
        assert_eq!(db.run(|connection| connection.query_row("SELECT count(*) FROM timeline_events", [], |row| row.get::<_, i64>(0)).map_err(error)).await.unwrap(), 5);
        let store = SqliteTimelineStore::new(db.clone());
        for session in ["first", "failed", "queued"] {
            store.create_session(session, &SessionConfig::default()).await.unwrap();
        }
        let timeline = Timeline::new(Ctx::root().unwrap(), key("failed"), vec![], store.clone());
        let (first, committed) = tokio::sync::oneshot::channel();
        let (queued, rejected) = tokio::sync::oneshot::channel();
        {
            let _connection = db
                .connection
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let callback = Box::new(move |result| {
                let _ = first.send(result);
            });
            store.append(key("first"), vec![record(1)], callback).unwrap();
            assert!(store.admission.lock().unwrap().sender.send(Command::Panic).is_ok());
            timeline.append(EventDraft::new(EventKind::InputMessage(InputMessageData::text("pending", None)))).unwrap();
            store.append(key("queued"), vec![record(1)], Box::new(move |result| { let _ = queued.send(result); })).unwrap();
        }
        committed.await.unwrap().unwrap();
        assert!(rejected.await.unwrap().is_err(), "an accepted callback must receive an error, not disappear");
        assert!(close_timeline(&timeline).await.is_err());
        let (unexpected, unaccepted) = tokio::sync::oneshot::channel();
        let released = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let resource = CallbackResource { store: store.clone(), released: released.clone() };
        assert!(store.append(key("queued"), vec![record(1)], Box::new(move |_| { drop(resource); let _ = unexpected.send(()); })).is_err());
        assert!(unaccepted.await.is_err(), "a rejected append must not invoke its callback");
        assert!(released.load(std::sync::atomic::Ordering::SeqCst), "rejected callback resources must be released outside admission");
        assert!(store.close().await.is_err());
        assert_eq!(db.run(|connection| connection.query_row("SELECT count(*) FROM timeline_events", [], |row| row.get::<_, i64>(0)).map_err(error)).await.unwrap(), 6);
        db.close().await.unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }).await.expect("panic recovery and close must not hang");
}

#[cfg(test)]
#[tokio::test]
async fn release_flow_preserves_history_and_tolerates_a_stopped_writer() {
    use std::{
        future::Future,
        task::{Context, Waker},
    };
    let directory = std::env::temp_dir().join(format!("dim-release-{}", uuid::Uuid::new_v4()));
    let db = SqliteStorage::open(directory.join("dimcode.sqlite")).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    store
        .create_session("session", &SessionConfig::default())
        .await
        .unwrap();
    let key = TimelineKey {
        session_id: "session".into(),
        branch_id: "main".into(),
    };
    let record = |sequence| StoredEvent {
        event: Arc::new(AgentEvent {
            id: uuid::Uuid::new_v4().to_string(),
            sequence,
            create_at: dim_agent_runtime::core::unix_millis(),
            tags: None,
            parent_call_id: None,
            kind: EventKind::InputMessage(dim_agent_types::InputMessageData::text("saved", None)),
        }),
        trace: None,
        batch_end: sequence,
    };
    let (done, published) = tokio::sync::oneshot::channel();
    store
        .append(
            key.clone(),
            vec![record(1)],
            Box::new(move |result| {
                let _ = done.send(result);
            }),
        )
        .unwrap();
    published.await.unwrap().unwrap();
    store.release_session("session").await.unwrap();
    store.release_session("session").await.unwrap();
    store.release_session("unknown").await.unwrap();
    let mut release = Box::pin(store.release_session("session"));
    let (done, pending) = tokio::sync::oneshot::channel();
    {
        let _connection = db.connection.lock().unwrap();
        store
            .append(
                key.clone(),
                vec![record(2)],
                Box::new(move |result| {
                    let _ = done.send(result);
                }),
            )
            .unwrap();
        assert!(
            store
                .admission
                .lock()
                .unwrap()
                .sender
                .send(Command::Close)
                .is_ok()
        );
        assert!(
            release
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
    }
    release.await.unwrap();
    pending.await.unwrap().unwrap();
    store.release_session("session").await.unwrap();
    assert_eq!(store.head(&key).await.unwrap(), 2);
    assert_eq!(
        store.read_stored_page(&key, 0, 2, 2).await.unwrap().len(),
        2
    );
    assert!(store.close().await.is_err());
    store.release_session("session").await.unwrap();
    db.close().await.unwrap();
    std::fs::remove_dir_all(directory).unwrap();
}

#[cfg(test)]
#[tokio::test]
async fn read_stored_page_preserves_trace_id_and_batch_end_across_128_event_boundary() {
    use dim_agent_runtime::TraceStep;
    use dim_agent_types::{EventDraft, InputMessageData};

    let directory =
        std::env::temp_dir().join(format!("dim-read-stored-page-{}", uuid::Uuid::new_v4()));
    let db = SqliteStorage::open(directory.join("dimcode.sqlite")).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    store
        .create_session("session", &SessionConfig::default())
        .await
        .unwrap();
    let key = TimelineKey {
        session_id: "session".into(),
        branch_id: ROOT_BRANCH_ID.into(),
    };
    let trace_for = |id: &str, step: &str| TimelineTrace {
        event_id: id.into(),
        original: EventDraft::new(EventKind::InputMessage(InputMessageData::text(
            "before", None,
        ))),
        steps: vec![TraceStep {
            handler: step.into(),
            result: Some(EventDraft::new(EventKind::InputMessage(
                InputMessageData::text("after", None),
            ))),
        }],
    };
    let batch: Vec<StoredEvent> = (1..=130)
        .map(|sequence| {
            let id = format!("main-{sequence}");
            StoredEvent {
                event: Arc::new(AgentEvent {
                    id: id.clone(),
                    sequence,
                    create_at: sequence,
                    tags: None,
                    parent_call_id: None,
                    kind: EventKind::InputMessage(InputMessageData::text("after", None)),
                }),
                trace: (sequence == 129).then(|| trace_for(&id, "cross-page")),
                batch_end: 130,
            }
        })
        .collect();
    let tail = StoredEvent {
        event: Arc::new(AgentEvent {
            id: "main-131".into(),
            sequence: 131,
            create_at: 131,
            tags: None,
            parent_call_id: None,
            kind: EventKind::InputMessage(InputMessageData::text("after", None)),
        }),
        trace: Some(trace_for("main-131", "second-page")),
        batch_end: 131,
    };
    for records in [batch, vec![tail]] {
        let (done, wait) = tokio::sync::oneshot::channel();
        store
            .append(
                key.clone(),
                records,
                Box::new(move |result| {
                    let _ = done.send(result);
                }),
            )
            .unwrap();
        wait.await.unwrap().unwrap();
    }

    let first_page = store.read_stored_page(&key, 0, 128, 131).await.unwrap();
    assert_eq!(first_page.len(), 130);
    assert_eq!(first_page[128].event.id, "main-129");
    assert_eq!(first_page[128].batch_end, 130);
    assert_eq!(
        serde_json::to_value(&first_page[128].trace).unwrap(),
        serde_json::to_value(Some(trace_for("main-129", "cross-page"))).unwrap()
    );
    let second_page = store.read_stored_page(&key, 130, 128, 131).await.unwrap();
    assert_eq!(second_page.len(), 1);
    assert_eq!(second_page[0].event.id, "main-131");
    assert_eq!(second_page[0].batch_end, 131);
    assert_eq!(
        serde_json::to_value(&second_page[0].trace).unwrap(),
        serde_json::to_value(Some(trace_for("main-131", "second-page"))).unwrap()
    );

    store.close().await.unwrap();
    db.close().await.unwrap();
    std::fs::remove_dir_all(directory).unwrap();
}

#[cfg(test)]
mod fork_branch_tests {
    use super::*;
    use crate::storage::fork_chain::ForkFacts;
    use dim_agent_types::InputMessageData;

    struct Fixture {
        directory: std::path::PathBuf,
        db: Arc<SqliteStorage>,
        store: Arc<SqliteTimelineStore>,
    }

    impl Fixture {
        async fn new() -> Fixture {
            let directory =
                std::env::temp_dir().join(format!("dim-fork-branch-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&directory).unwrap();
            let db = SqliteStorage::open(directory.join("dimcode.sqlite")).unwrap();
            let store = SqliteTimelineStore::new(db.clone());
            store
                .create_session("source", &SessionConfig::default())
                .await
                .unwrap();
            Fixture {
                directory,
                db,
                store,
            }
        }

        async fn append(&self, branch: &str, events: Vec<AgentEvent>) {
            let events = events
                .into_iter()
                .map(|event| {
                    let end = event.sequence;
                    (event, end)
                })
                .collect();
            self.append_batch(branch, events).await;
        }

        async fn append_batch(&self, branch: &str, events: Vec<(AgentEvent, u64)>) {
            let records = events
                .into_iter()
                .map(|(event, batch_end)| StoredEvent {
                    batch_end,
                    event: Arc::new(event),
                    trace: None,
                })
                .collect();
            self.append_records(branch, records).await;
        }

        async fn append_records(&self, branch: &str, records: Vec<StoredEvent>) {
            let key = TimelineKey {
                session_id: "source".into(),
                branch_id: branch.into(),
            };
            let (done, published) = tokio::sync::oneshot::channel();
            self.store
                .append(
                    key,
                    records,
                    Box::new(move |result| {
                        let _ = done.send(result);
                    }),
                )
                .unwrap();
            published.await.unwrap().unwrap();
        }

        fn event(id: &str, sequence: u64, kind: EventKind) -> AgentEvent {
            AgentEvent {
                id: id.into(),
                sequence,
                create_at: sequence,
                tags: None,
                parent_call_id: None,
                kind,
            }
        }

        async fn rows(&self, sql: &'static str, session: &str) -> Vec<String> {
            let session = session.to_owned();
            self.db
                .run_read(move |connection| {
                    connection
                        .prepare(sql)
                        .map_err(error)?
                        .query_map([&session], |row| row.get(0))
                        .map_err(error)?
                        .collect::<rusqlite::Result<Vec<String>>>()
                        .map_err(error)
                })
                .await
                .unwrap()
        }

        async fn count(&self, sql: &'static str, session: &str) -> i64 {
            let session = session.to_owned();
            self.db
                .run_read(move |connection| {
                    connection
                        .query_row(sql, [&session], |row| row.get(0))
                        .map_err(error)
                })
                .await
                .unwrap()
        }

        fn close(self) {
            std::fs::remove_dir_all(self.directory).unwrap();
        }

        async fn shut(&self) {
            self.store.close().await.unwrap();
            self.db.close().await.unwrap();
        }

        async fn export(&self, session: &str) -> Result<Vec<serde_json::Value>> {
            let mut out = Vec::new();
            crate::storage::export_timeline(
                self.directory.join("dimcode.sqlite"),
                session,
                &mut out,
            )
            .await?;
            Ok(String::from_utf8(out)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect())
        }

        async fn arrays(&self, session: &str) -> Vec<String> {
            self.rows(
                "SELECT hex(array_id) || ':' || COUNT(*) FROM timeline_array_elements \
                 WHERE session_id=?1 GROUP BY array_id ORDER BY 1",
                session,
            )
            .await
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_branch_fork_keeps_an_event_level_provider_output() {
        use dim_agent_types::{
            BranchCreateAt, BranchCreateData, BranchSource, BranchStartData, MessagePart,
            ModelContentData, ProviderResponseOutput,
        };
        let fixture = Fixture::new().await;
        fixture
            .append(
                "main",
                vec![Fixture::event(
                    "create",
                    1,
                    EventKind::BranchCreate(BranchCreateData {
                        at: BranchCreateAt::Sequence { sequence: 0 },
                        source: BranchSource::User {
                            operation_id: "edit".into(),
                        },
                        branch: "child".into(),
                        prompt: "edited".into(),
                        title: None,
                        creation_key: None,
                        replace: true,
                    }),
                )],
            )
            .await;
        let output = ProviderResponseOutput {
            model_id: "test".into(),
            endpoint: "mock/endpoint".into(),
            items: vec![
                serde_json::json!({"type": "message", "payload": "o".repeat(3000)})
                    .as_object()
                    .unwrap()
                    .clone(),
            ],
        };
        fixture
            .append(
                "child",
                vec![
                    Fixture::event(
                        "opening",
                        1,
                        EventKind::BranchStart(BranchStartData {
                            parent: Some("main".into()),
                            create_event: Some(1),
                        }),
                    ),
                    Fixture::event(
                        "final",
                        2,
                        EventKind::ModelContent(ModelContentData {
                            turn_id: "turn".into(),
                            request_id: "request".into(),
                            content: vec![MessagePart::Text {
                                text: "done".into(),
                                start_time: None,
                                end_time: None,
                                provider_metadata: None,
                            }],
                            response_output: Some(output),
                        }),
                    ),
                ],
            )
            .await;
        let sql =
            "SELECT hex(hash) FROM timeline_content WHERE session_id=?1 AND kind='response-output'";
        let original = fixture.rows(sql, "source").await;
        assert_eq!(original.len(), 1);
        let config = serde_json::to_string(&SessionConfig::default()).unwrap();
        fixture
            .store
            .fork_branch_session(
                "source",
                "fork",
                &[("main".into(), 0), ("child".into(), 2)],
                &ForkFacts::default(),
                &config,
                false,
            )
            .await
            .unwrap();
        let copied = fixture.rows(sql, "fork").await;
        fixture.close();
        assert_eq!(
            copied, original,
            "a final response has no later request to keep its output alive"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_branch_fork_settles_attachment_records_with_their_inputs() {
        let fixture = Fixture::new().await;
        let companion = |name: &str, field: &str, id: &str| {
            EventKind::Extension(
                dim_agent_types::ExtensionEvent::new(
                    "attachments",
                    name,
                    serde_json::json!({field: id, "attachments": []}),
                )
                .unwrap(),
            )
        };
        fixture
            .append_batch(
                "main",
                vec![
                    (
                        Fixture::event(
                            "kept-attachments",
                            1,
                            companion("referenced", "inputId", "kept"),
                        ),
                        2,
                    ),
                    (
                        Fixture::event(
                            "kept",
                            2,
                            EventKind::InputMessage(InputMessageData::text("kept", None)),
                        ),
                        2,
                    ),
                    (
                        Fixture::event(
                            "queued-attachments",
                            3,
                            companion("referenced", "inputId", "queued"),
                        ),
                        4,
                    ),
                    (
                        Fixture::event(
                            "queued",
                            4,
                            EventKind::InputMessage(InputMessageData::text(
                                "queued",
                                Some(dim_agent_types::InputMode::Queue),
                            )),
                        ),
                        4,
                    ),
                    (
                        Fixture::event(
                            "queued-steer",
                            5,
                            companion("steer-candidate", "withdrawId", "queued-withdraw"),
                        ),
                        6,
                    ),
                    (
                        Fixture::event(
                            "queued-withdraw",
                            6,
                            EventKind::InputWithdraw(dim_agent_types::InputWithdrawData {
                                input_id: "queued".into(),
                                reason: None,
                                steer: None,
                            }),
                        ),
                        6,
                    ),
                    (
                        Fixture::event(
                            "kept-steer",
                            7,
                            companion("steer-candidate", "withdrawId", "kept-withdraw"),
                        ),
                        8,
                    ),
                    (
                        Fixture::event(
                            "kept-withdraw",
                            8,
                            EventKind::InputWithdraw(dim_agent_types::InputWithdrawData {
                                input_id: "kept".into(),
                                reason: None,
                                steer: None,
                            }),
                        ),
                        8,
                    ),
                    (
                        Fixture::event(
                            "main-9",
                            9,
                            EventKind::BranchCreate(dim_agent_types::BranchCreateData {
                                at: dim_agent_types::BranchCreateAt::Sequence { sequence: 8 },
                                source: dim_agent_types::BranchSource::User {
                                    operation_id: "edit".into(),
                                },
                                branch: "child".into(),
                                prompt: "edited".into(),
                                title: None,
                                creation_key: None,
                                replace: true,
                            }),
                        ),
                        9,
                    ),
                ],
            )
            .await;
        fixture
            .append_batch(
                "child",
                vec![
                    (
                        Fixture::event(
                            "child-1",
                            1,
                            EventKind::BranchStart(dim_agent_types::BranchStartData {
                                parent: Some("main".into()),
                                create_event: Some(9),
                            }),
                        ),
                        1,
                    ),
                    (
                        Fixture::event(
                            "child-2",
                            2,
                            EventKind::InputMessage(InputMessageData::text("edited", None)),
                        ),
                        2,
                    ),
                ],
            )
            .await;
        let mut facts = ForkFacts::default();
        facts.consumed_inputs.insert("kept".into());
        let segments = vec![("main".to_owned(), 8), ("child".to_owned(), 2)];
        let config = serde_json::to_string(&SessionConfig::default()).unwrap();
        fixture
            .store
            .fork_branch_session("source", "fork", &segments, &facts, &config, false)
            .await
            .unwrap();
        assert_eq!(
            fixture
                .rows(
                    "SELECT json_extract(body,'$.record.event.data.inputId') FROM timeline_events \
                     WHERE session_id=?1 AND kind='attachments/referenced'",
                    "fork"
                )
                .await,
            vec!["kept"],
            "an attachment record follows the input it names"
        );
        assert_eq!(
            fixture
                .rows(
                    "SELECT json_extract(body,'$.record.event.data.withdrawId') FROM timeline_events \
                     WHERE session_id=?1 AND kind='attachments/steer-candidate'",
                    "fork"
                )
                .await,
            vec!["kept-withdraw"],
            "a steer candidate follows the withdrawal it belongs to"
        );
        fixture.close();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_branch_fork_settles_unfinished_ancestor_work() {
        let fixture = Fixture::new().await;
        fixture
            .append_batch(
                "main",
                vec![
                    Fixture::event(
                        "main-1",
                        1,
                        EventKind::InputMessage(InputMessageData::text("kept question", None)),
                    ),
                    Fixture::event(
                        "main-2",
                        2,
                        EventKind::TurnStart(dim_agent_types::TurnStartData {
                            turn_id: "t1".into(),
                        }),
                    ),
                    Fixture::event(
                        "queued-attachments",
                        3,
                        EventKind::Extension(
                            dim_agent_types::ExtensionEvent::new(
                                "attachments",
                                "referenced",
                                serde_json::json!({
                                    "inputId": "queued",
                                    "attachments": [{"id": "file", "name": "note.txt"}]
                                }),
                            )
                            .unwrap(),
                        ),
                    ),
                    Fixture::event(
                        "queued",
                        4,
                        EventKind::InputMessage(InputMessageData::text(
                            "queued before the cut",
                            Some(dim_agent_types::InputMode::Queue),
                        )),
                    ),
                    Fixture::event(
                        "main-4",
                        5,
                        EventKind::ExecStarted(dim_agent_types::ExecStartedData {
                            turn_id: "t1".into(),
                            request_id: "r1".into(),
                            call_id: "call".into(),
                            task_id: "running".into(),
                            description: "sleep".into(),
                            title: None,
                            output_path: String::new(),
                            env: None,
                        }),
                    ),
                    Fixture::event(
                        "main-5",
                        6,
                        EventKind::BranchCreate(dim_agent_types::BranchCreateData {
                            at: dim_agent_types::BranchCreateAt::Sequence { sequence: 5 },
                            source: dim_agent_types::BranchSource::User {
                                operation_id: "operation".into(),
                            },
                            branch: "child".into(),
                            prompt: "child prompt".into(),
                            title: None,
                            creation_key: None,
                            replace: true,
                        }),
                    ),
                    Fixture::event(
                        "main-6",
                        7,
                        EventKind::Extension(
                            dim_agent_types::ExtensionEvent::new(
                                "host-config",
                                "updated",
                                serde_json::json!({"settings": {"tools": ["read"]}}),
                            )
                            .unwrap(),
                        ),
                    ),
                    Fixture::event(
                        "main-8",
                        8,
                        EventKind::Extension(
                            dim_agent_types::ExtensionEvent::new(
                                "host-config",
                                "updated",
                                serde_json::json!({"settings": {"tools": ["wait"]}}),
                            )
                            .unwrap(),
                        ),
                    ),
                ]
                .into_iter()
                .map(|event| {
                    let end = if (3..=4).contains(&event.sequence) {
                        4
                    } else {
                        event.sequence
                    };
                    (event, end)
                })
                .collect(),
            )
            .await;
        fixture
            .append_batch(
                "child",
                vec![
                    (
                        Fixture::event(
                            "child-1",
                            1,
                            EventKind::BranchStart(dim_agent_types::BranchStartData {
                                parent: Some("main".into()),
                                create_event: Some(6),
                            }),
                        ),
                        1,
                    ),
                    (
                        Fixture::event(
                            "child-2",
                            2,
                            EventKind::InputMessage(InputMessageData::text("edited question", None)),
                        ),
                        2,
                    ),
                    (
                        Fixture::event(
                            "child-3",
                            3,
                            EventKind::PromptChanged(dim_agent_types::PromptChangedData {
                                timeline: "child".into(),
                                revision: "prompt-1".into(),
                                previous: None,
                                reason: dim_agent_types::PromptChangeReason::Initialize,
                                changes: vec![dim_agent_types::PromptChange::Set {
                                    entry: dim_agent_types::PromptEntry {
                                        source: "dim/session".into(),
                                        version: "prompt-1".into(),
                                        body: "child prompt".into(),
                                        scope: dim_agent_types::PromptScope::Branch {
                                            timeline: "child".into(),
                                        },
                                        delivery: dim_agent_types::PromptDelivery::System,
                                        order: 0,
                                    },
                                }],
                                inputs: vec![],
                            }),
                        ),
                        5,
                    ),
                    (
                        Fixture::event(
                            "child-4",
                            4,
                            EventKind::Extension(
                                dim_agent_types::ExtensionEvent::new(
                                    "host-config",
                                    "adopted",
                                    serde_json::json!({"separated": true, "version": 7, "tools": null}),
                                )
                                .unwrap(),
                            ),
                        ),
                        5,
                    ),
                    (
                        Fixture::event(
                            "child-4b",
                            5,
                            EventKind::Extension(
                                dim_agent_types::ExtensionEvent::new(
                                    "host-config",
                                    "adopted",
                                    serde_json::json!({"separated": true, "version": 8, "tools": null}),
                                )
                                .unwrap(),
                            ),
                        ),
                        5,
                    ),
                    (
                        Fixture::event(
                            "child-5",
                            6,
                            EventKind::TurnStart(dim_agent_types::TurnStartData {
                                turn_id: "t2".into(),
                            }),
                        ),
                        6,
                    ),
                    (
                        Fixture::event(
                            "child-6",
                            7,
                            EventKind::ContextPrepare(dim_agent_types::ContextPrepareData {
                                turn_id: "t2".into(),
                                request_id: "r2".into(),
                                through: 3,
                                request: Arc::new(dim_agent_types::ModelRequest::new(
                                    "provider",
                                    "model",
                                    vec![dim_agent_types::Message::text(
                                        dim_agent_types::Role::User,
                                        "edited question",
                                    )],
                                )),
                                configuration: None,
                                prompt: None,
                                recovery: None,
                                failure_chain: None,
                            }),
                        ),
                        7,
                    ),
                    (
                        Fixture::event(
                            "child-7",
                            8,
                            EventKind::ContextPrepare(dim_agent_types::ContextPrepareData {
                                turn_id: "t2".into(),
                                request_id: "r2".into(),
                                through: 7,
                                request: Arc::new(dim_agent_types::ModelRequest::new(
                                    "provider",
                                    "model",
                                    vec![dim_agent_types::Message::text(
                                        dim_agent_types::Role::User,
                                        "edited question",
                                    )],
                                )),
                                configuration: None,
                                prompt: None,
                                recovery: None,
                                failure_chain: None,
                            }),
                        ),
                        8,
                    ),
                ],
            )
            .await;

        let mut facts = ForkFacts::default();
        facts.consumed_inputs.insert("main-1".into());
        facts.unfinished_execs.insert("running".into());
        facts.host_updates.insert(
            7,
            Fixture::event(
                "main-6",
                7,
                EventKind::Extension(
                    dim_agent_types::ExtensionEvent::new(
                        "host-config",
                        "updated",
                        serde_json::json!({"settings": {"tools": ["read"]}}),
                    )
                    .unwrap(),
                ),
            ),
        );
        facts.host_updates.insert(
            8,
            Fixture::event(
                "main-8",
                8,
                EventKind::Extension(
                    dim_agent_types::ExtensionEvent::new(
                        "host-config",
                        "updated",
                        serde_json::json!({"settings": {"tools": ["wait"]}}),
                    )
                    .unwrap(),
                ),
            ),
        );
        let segments = vec![("main".to_owned(), 5), ("child".to_owned(), 8)];
        let config = serde_json::to_string(&SessionConfig::default()).unwrap();
        fixture
            .store
            .fork_branch_session("source", "fork", &segments, &facts, &config, false)
            .await
            .unwrap();

        assert_eq!(
            fixture
                .rows(
                    "SELECT kind FROM timeline_events WHERE session_id=?1 ORDER BY sequence",
                    "fork"
                )
                .await,
            vec![
                "input/message",
                "turn/start",
                "turn/end",
                "branch/start",
                "input/message",
                "host-config/updated",
                "host-config/updated",
                "prompt/changed",
                "host-config/adopted",
                "host-config/adopted",
                "prompt-state/recovered",
                "turn/start",
                "context/prepare",
                "context/prepare",
                "turn/end",
                "session/forked",
            ]
        );
        assert_eq!(
            fixture
                .rows(
                    "SELECT CAST(json_extract(body,'$.record.event.data.through') AS TEXT) \
                     FROM timeline_events WHERE session_id=?1 AND kind='context/prepare' \
                     ORDER BY sequence",
                    "fork"
                )
                .await,
            vec!["8", "13"],
            "each copied update and recovery record shifts every later reference"
        );
        assert_eq!(
            fixture
                .rows(
                    "SELECT json_extract(body,'$.record.event.id') FROM timeline_events \
                     WHERE session_id=?1 AND sequence IN (8, 13) ORDER BY sequence",
                    "fork"
                )
                .await,
            vec!["child-3", "child-6"],
            "the shifted references name the events they came from"
        );
        assert_eq!(
            fixture
                .count(
                    "SELECT COUNT(*) FROM timeline_events WHERE session_id=?1 \
                     AND json_extract(body,'$.record.event.data.version')=6",
                    "fork"
                )
                .await,
            1,
            "the adopted version is rewritten to the copied update"
        );
        assert_eq!(
            fixture
                .count(
                    "SELECT COUNT(*) FROM timeline_events WHERE session_id=?1 \
                     AND json_extract(body,'$.record.event.data.version')=7",
                    "fork"
                )
                .await,
            1,
            "a second adoption in the same batch names its own copied update"
        );
        assert_eq!(
            fixture
                .count(
                    "SELECT COUNT(*) FROM timeline_events WHERE session_id=?1 AND kind LIKE 'exec/%'",
                    "fork"
                )
                .await,
            0,
            "a running ancestor command does not carry over"
        );
        assert_eq!(
            fixture
                .count(
                    "SELECT COUNT(*) FROM timeline_events WHERE session_id=?1 AND branch_id<>'main'",
                    "fork"
                )
                .await,
            0
        );
        assert_eq!(
            fixture
                .count(
                    "SELECT COUNT(*) FROM timeline_events WHERE session_id=?1 \
                     AND kind='attachments/referenced'",
                    "source"
                )
                .await,
            1
        );
        assert_eq!(
            fixture
                .count(
                    "SELECT COUNT(*) FROM timeline_events WHERE session_id=?1 \
                     AND kind='attachments/referenced'",
                    "fork"
                )
                .await,
            0,
            "the stripped input takes its attachment record with it"
        );
        assert_eq!(
            fixture
                .count(
                    "SELECT COUNT(*) FROM timeline_branches WHERE session_id=?1",
                    "fork"
                )
                .await,
            1
        );

        fixture
            .db
            .run(|connection| {
                connection
                    .execute_batch(
                        "CREATE TRIGGER fail_fork_publish BEFORE INSERT ON agent_sessions \
                         WHEN NEW.session_id='late_failure' AND EXISTS \
                         (SELECT 1 FROM timeline_events WHERE session_id=NEW.session_id \
                          AND kind='session/forked') \
                         BEGIN SELECT RAISE(ABORT, 'fork publication failure'); END;",
                    )
                    .map_err(error)
            })
            .await
            .unwrap();
        let late = fixture
            .store
            .fork_branch_session("source", "late_failure", &segments, &facts, &config, false)
            .await
            .unwrap_err();
        assert!(
            late.to_string().contains("fork publication failure"),
            "{late}"
        );
        for sql in [
            "SELECT COUNT(*) FROM agent_sessions WHERE session_id=?1",
            "SELECT COUNT(*) FROM timeline_branches WHERE session_id=?1",
            "SELECT COUNT(*) FROM timeline_events WHERE session_id=?1",
            "SELECT COUNT(*) FROM timeline_content WHERE session_id=?1",
            "SELECT COUNT(*) FROM session_file_owners WHERE session_id=?1",
            "SELECT COUNT(*) FROM session_output_owners WHERE session_id=?1",
        ] {
            assert_eq!(fixture.count(sql, "late_failure").await, 0, "{sql}");
        }
        fixture
            .db
            .run(|connection| {
                connection
                    .execute_batch("DROP TRIGGER fail_fork_publish;")
                    .map_err(error)
            })
            .await
            .unwrap();
        fixture
            .store
            .fork_branch_session("source", "late_failure", &segments, &facts, &config, false)
            .await
            .unwrap();
        assert_eq!(
            fixture
                .count(
                    "SELECT COUNT(*) FROM timeline_events WHERE session_id=?1 AND kind='session/forked'",
                    "late_failure",
                )
                .await,
            1
        );

        let failed = fixture
            .store
            .fork_branch_session(
                "source",
                "half",
                &[("child".to_owned(), 4)],
                &ForkFacts::default(),
                &config,
                false,
            )
            .await;
        assert!(failed.is_err(), "a chain without its root is refused");
        assert_eq!(
            fixture
                .count(
                    "SELECT COUNT(*) FROM agent_sessions WHERE session_id=?1",
                    "half"
                )
                .await,
            0,
            "a refused fork leaves no Session behind"
        );
        assert_eq!(
            fixture
                .count(
                    "SELECT COUNT(*) FROM timeline_events WHERE session_id=?1",
                    "half"
                )
                .await,
            0
        );
        fixture.close();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_branch_fork_rewrites_child_branch_keys() {
        let key = "state:review2-scope:{\"kind\":\"branch\",\"timeline\":\"child\"}";
        let task = "state:review-child-scope:{\"kind\":\"task\",\"timeline\":\"child\",\"id\":\"task-child\"}";
        let tools = "state:dim/codemode/tools:branch:child";
        let fixture = Fixture::new().await;
        fixture
            .append(
                "main",
                vec![Fixture::event(
                    "main-1",
                    1,
                    EventKind::BranchCreate(dim_agent_types::BranchCreateData {
                        at: dim_agent_types::BranchCreateAt::Sequence { sequence: 0 },
                        source: dim_agent_types::BranchSource::User {
                            operation_id: "edit".into(),
                        },
                        branch: "child".into(),
                        prompt: "edited".into(),
                        title: None,
                        creation_key: None,
                        replace: true,
                    }),
                )],
            )
            .await;
        let compaction: AgentEvent = serde_json::from_value(serde_json::json!({
            "id": "child-compaction",
            "sequence": 8,
            "create_at": 8,
            "type": "context",
            "name": "compaction",
            "data": {
                "through": 7,
                "status": "completed",
                "retain_from": "child-rule",
                "replacement": [{"role": "user", "content": "summary"}],
                "strategy": "summary",
                "diagnostics": {
                    "reason": "manual",
                    "trigger": "manual",
                    "estimatedInputTokens": 1.0,
                    "entriesReplaced": 1,
                    "modelCallCount": 0,
                    "durationMs": 0,
                    "strategy": {"kind": "summary"}
                },
                "context_baseline": [{
                    "key": key,
                    "sourceEvent": "child-consumed",
                    "message": {"role": "user", "content": "rule"}
                }]
            }
        }))
        .unwrap();
        fixture
            .append(
                "child",
                vec![
                    Fixture::event(
                        "child-opening",
                        1,
                        EventKind::BranchStart(dim_agent_types::BranchStartData {
                            parent: Some("main".into()),
                            create_event: Some(1),
                        }),
                    ),
                    Fixture::event(
                        "child-rule",
                        2,
                        EventKind::InputMessage(dim_agent_types::InputMessageData {
                            blocks: vec![dim_agent_types::InputBlock::Raw {
                                text: "rule".into(),
                                key: Some(key.into()),
                                retire: false,
                            }],
                            ..Default::default()
                        }),
                    ),
                    Fixture::event(
                        "child-consumed",
                        3,
                        EventKind::InputConsumed(dim_agent_types::InputConsumedData {
                            input_id: "child-rule".into(),
                        }),
                    ),
                    Fixture::event(
                        "child-task",
                        4,
                        EventKind::InputMessage(dim_agent_types::InputMessageData {
                            blocks: vec![dim_agent_types::InputBlock::Raw {
                                text: "task".into(),
                                key: Some(task.into()),
                                retire: false,
                            }],
                            ..Default::default()
                        }),
                    ),
                    Fixture::event(
                        "child-task-consumed",
                        5,
                        EventKind::InputConsumed(dim_agent_types::InputConsumedData {
                            input_id: "child-task".into(),
                        }),
                    ),
                    Fixture::event(
                        "child-tools",
                        6,
                        EventKind::InputMessage(dim_agent_types::InputMessageData {
                            blocks: vec![dim_agent_types::InputBlock::Raw {
                                text: "tools".into(),
                                key: Some(tools.into()),
                                retire: false,
                            }],
                            ..Default::default()
                        }),
                    ),
                    Fixture::event(
                        "child-tools-consumed",
                        7,
                        EventKind::InputConsumed(dim_agent_types::InputConsumedData {
                            input_id: "child-tools".into(),
                        }),
                    ),
                    compaction,
                ],
            )
            .await;
        let mut facts = ForkFacts::default();
        facts.consumed_inputs.insert("child-rule".into());
        facts.consumed_inputs.insert("child-task".into());
        facts.consumed_inputs.insert("child-tools".into());
        let segments = vec![("main".to_owned(), 0), ("child".to_owned(), 8)];
        let config = serde_json::to_string(&SessionConfig::default()).unwrap();
        fixture
            .store
            .fork_branch_session("source", "fork", &segments, &facts, &config, false)
            .await
            .unwrap();
        assert_eq!(
            fixture
                .rows(
                    "SELECT json_extract(body,'$.record.event.data.context_baseline[0].key') \
                     FROM timeline_events WHERE session_id=?1 AND kind='context/compaction'",
                    "source"
                )
                .await,
            vec![key],
            "the source records the child branch in its baseline"
        );
        let expected = key.replace("child", "main");
        let expected_task = "state:review-child-scope:{\"kind\":\"task\",\"timeline\":\"main\",\"id\":\"task-child\"}";
        let expected_tools = "state:dim/codemode/tools:branch:main";
        assert_eq!(
            fixture
                .rows(
                    "SELECT json_extract(body,'$.record.event.data.context_baseline[0].key') \
                     FROM timeline_events WHERE session_id=?1 AND kind='context/compaction'",
                    "fork"
                )
                .await,
            vec![expected.as_str()],
            "the copied baseline names the root branch"
        );
        assert_eq!(
            fixture
                .rows(
                    "SELECT json_extract(body,'$.record.event.data.blocks[0].key') \
                     FROM timeline_events WHERE session_id=?1 AND kind='input/message' \
                     ORDER BY sequence",
                    "source"
                )
                .await,
            vec![key, task, tools],
            "the source keeps the child branch and the names that contain it"
        );
        assert_eq!(
            fixture
                .rows(
                    "SELECT json_extract(body,'$.record.event.data.blocks[0].key') \
                     FROM timeline_events WHERE session_id=?1 AND kind='input/message' \
                     ORDER BY sequence",
                    "fork"
                )
                .await,
            vec![expected.as_str(), expected_task, expected_tools],
            "the copied inputs name the root branch and keep their sources and task ids"
        );
        fixture.close();
    }

    fn change_kind(label: &str) -> EventKind {
        let changes = (0..20)
            .map(|index| dim_agent_types::PromptChange::Set {
                entry: dim_agent_types::PromptEntry {
                    source: format!("{label}-{index}"),
                    version: "v1".into(),
                    body: format!("{label} {}", "b".repeat(240)),
                    scope: dim_agent_types::PromptScope::Branch {
                        timeline: "main".into(),
                    },
                    delivery: dim_agent_types::PromptDelivery::Context,
                    order: index,
                },
            })
            .collect();
        EventKind::PromptChanged(dim_agent_types::PromptChangedData {
            timeline: "main".into(),
            revision: label.into(),
            previous: None,
            reason: dim_agent_types::PromptChangeReason::Refresh,
            changes,
            inputs: vec![],
        })
    }

    fn draft(label: &str) -> dim_agent_types::EventDraft {
        dim_agent_types::EventDraft {
            id: None,
            tags: None,
            parent_call_id: None,
            kind: change_kind(label),
        }
    }

    async fn traced_fixture() -> Fixture {
        let fixture = Fixture::new().await;
        let custom = (0..20)
            .map(|index| serde_json::json!({"index": index, "body": "c".repeat(240)}))
            .collect::<Vec<_>>();
        fixture
            .append_records(
                "main",
                vec![
                    StoredEvent {
                        event: Arc::new(Fixture::event("traced", 1, change_kind("committed"))),
                        trace: Some(TimelineTrace {
                            event_id: "traced".into(),
                            original: draft("original"),
                            steps: vec![dim_agent_runtime::TraceStep {
                                handler: "rewritten".into(),
                                result: Some(draft("step")),
                            }],
                        }),
                        batch_end: 1,
                    },
                    StoredEvent {
                        event: Arc::new(Fixture::event(
                            "custom",
                            2,
                            EventKind::Extension(
                                dim_agent_types::ExtensionEvent::new(
                                    "custom",
                                    "array",
                                    serde_json::json!({"changes": custom}),
                                )
                                .unwrap(),
                            ),
                        )),
                        trace: None,
                        batch_end: 2,
                    },
                    StoredEvent {
                        event: Arc::new(Fixture::event(
                            "create",
                            3,
                            EventKind::BranchCreate(dim_agent_types::BranchCreateData {
                                at: dim_agent_types::BranchCreateAt::Sequence { sequence: 2 },
                                source: dim_agent_types::BranchSource::User {
                                    operation_id: "edit".into(),
                                },
                                branch: "child".into(),
                                prompt: "edited".into(),
                                title: None,
                                creation_key: None,
                                replace: true,
                            }),
                        )),
                        trace: None,
                        batch_end: 3,
                    },
                ],
            )
            .await;
        fixture
            .append(
                "child",
                vec![Fixture::event(
                    "child-1",
                    1,
                    EventKind::BranchStart(dim_agent_types::BranchStartData {
                        parent: Some("main".into()),
                        create_event: Some(3),
                    }),
                )],
            )
            .await;
        let config = serde_json::to_string(&SessionConfig::default()).unwrap();
        fixture
            .store
            .fork_branch_session(
                "source",
                "fork",
                &[("main".into(), 2), ("child".into(), 1)],
                &ForkFacts::default(),
                &config,
                false,
            )
            .await
            .unwrap();
        fixture
            .store
            .fork_session("source", "root", 2, &config)
            .await
            .unwrap();
        fixture
    }

    fn traced_changes(events: &[serde_json::Value]) -> Vec<serde_json::Value> {
        events
            .iter()
            .filter_map(|line| line.get("trace"))
            .filter(|trace| !trace.is_null())
            .map(|trace| {
                serde_json::json!([
                    trace["original"]["data"]["changes"],
                    trace["steps"][0]["result"]["data"]["changes"],
                ])
            })
            .collect()
    }

    fn event_changes(
        events: &[serde_json::Value],
        domain: &str,
        name: &str,
    ) -> Vec<serde_json::Value> {
        events
            .iter()
            .filter_map(|line| line.get("event"))
            .filter(|event| event["type"] == domain && event["name"] == name)
            .map(|event| event["data"]["changes"].clone())
            .collect()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_branch_fork_copies_the_arrays_its_trace_drafts_reference() {
        let fixture = traced_fixture().await;
        let source_arrays = fixture.arrays("source").await;
        let root_arrays = fixture.arrays("root").await;
        let fork_arrays = fixture.arrays("fork").await;
        assert_eq!(
            source_arrays.len(),
            4,
            "the source stores an array for the event, both drafts and the extension"
        );
        fixture.shut().await;
        let source = fixture.export("source").await.expect("the source exports");
        let root = fixture
            .export("root")
            .await
            .expect("the root fork exports its trace drafts");
        let fork = fixture
            .export("fork")
            .await
            .expect("the branch fork exports its trace drafts");
        fixture.close();
        assert_eq!(
            root_arrays, source_arrays,
            "the root copy stores every array its rows name"
        );
        assert_eq!(
            fork_arrays, source_arrays,
            "the branch copy stores every array its rows name"
        );
        let drafts = traced_changes(&source);
        assert_eq!(drafts.len(), 1, "the source keeps one traced event");
        let committed = event_changes(&source, "prompt", "changed");
        assert_eq!(committed.len(), 1);
        let (original, step) = (&drafts[0][0], &drafts[0][1]);
        for (name, array) in [("original", original), ("step", step)] {
            assert_eq!(
                array.as_array().map(Vec::len),
                Some(20),
                "the {name} draft carries its own array"
            );
        }
        assert_ne!(
            original, step,
            "the two draft arrays hold different changes"
        );
        assert_ne!(
            original, &committed[0],
            "the original differs from the event"
        );
        assert_ne!(
            step, &committed[0],
            "the step result differs from the event"
        );
        assert_eq!(
            traced_changes(&root),
            drafts,
            "the root copy keeps the same trace drafts"
        );
        assert_eq!(
            traced_changes(&fork),
            drafts,
            "the branch copy keeps the same trace drafts"
        );
        for (name, copied) in [("root", &root), ("fork", &fork)] {
            assert_eq!(
                event_changes(copied, "prompt", "changed"),
                committed,
                "the {name} copy keeps the committed change"
            );
            assert_eq!(
                event_changes(copied, "custom", "array"),
                event_changes(&source, "custom", "array"),
                "the {name} copy keeps the array another event names"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_branch_fork_exports_after_the_source_is_deleted() {
        let fixture = traced_fixture().await;
        fixture.shut().await;
        let before = fixture
            .export("fork")
            .await
            .expect("the branch fork exports its trace drafts");
        let db = SqliteStorage::open(fixture.directory.join("dimcode.sqlite")).unwrap();
        db.run_copy(|connection| drop_session(connection, "source"))
            .await
            .unwrap();
        db.close().await.unwrap();
        let after = fixture
            .export("fork")
            .await
            .expect("the branch fork exports after its source is gone");
        fixture.close();
        assert_eq!(
            after, before,
            "a fork keeps the arrays and content its own rows name"
        );
    }
}
