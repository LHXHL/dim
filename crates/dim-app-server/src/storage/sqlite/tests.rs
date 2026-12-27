use super::*;

#[cfg(test)]
#[tokio::test]
async fn saturated_reads_drain_errors_panics_and_cancellation_before_close() {
    use std::{future::Future, task::Poll};

    let directory = std::env::temp_dir().join(format!("dim-reader-close-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).unwrap();
    let db = SqliteStorage::open(directory.join("dimcode.sqlite")).unwrap();
    db.run(|connection| {
        connection
            .execute(
                "INSERT INTO settings_documents (source, version, document, imported_revision) \
                 VALUES ('user/test', 1, 'committed', 'revision')",
                [],
            )
            .map_err(storage)?;
        Ok(())
    })
    .await
    .unwrap();

    let (entered, mut ready) = tokio::sync::mpsc::unbounded_channel();
    let mut releases = Vec::new();
    let mut holders = Vec::new();
    for index in 0..READ_CONNECTIONS {
        let db = db.clone();
        let entered = entered.clone();
        let (release, blocked) = std::sync::mpsc::channel();
        releases.push(release);
        holders.push(tokio::spawn(async move {
            db.run_read(move |connection| {
                entered.send(()).unwrap();
                blocked.recv_timeout(Duration::from_secs(10)).unwrap();
                match index {
                    0 => {
                        connection.execute_batch("BEGIN").map_err(storage)?;
                        panic!("reader flow panic")
                    }
                    1 => Err(storage("reader flow error")),
                    _ => Ok(()),
                }
            })
            .await
        }));
    }
    for _ in 0..READ_CONNECTIONS {
        ready.recv().await.unwrap();
    }
    let mut reads = Vec::new();
    for _ in 0..24 {
        let db = db.clone();
        reads.push(tokio::spawn(async move {
            db.run_read(|connection| {
                assert!(
                    connection.is_autocommit(),
                    "a panic must roll back its read transaction"
                );
                connection
                    .query_row(
                        "SELECT document FROM settings_documents WHERE source='user/test'",
                        [],
                        |row| row.get::<_, String>(0),
                    )
                    .map_err(storage)
            })
            .await
        }));
    }
    let cancel = tokio_util::sync::CancellationToken::new();
    let cancelled = {
        let db = db.clone();
        let cancel = cancel.clone();
        tokio::spawn(async move {
            db.run_read_cancellable(cancel, |_| -> Result<()> {
                panic!("cancelled queued reads must not start SQL")
            })
            .await
        })
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if db.readers.state.lock().unwrap().running == READ_CONNECTIONS + 25 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the reader pool must saturate before shutdown");
    assert_eq!(db.reader_connections(), READ_CONNECTIONS);
    cancel.cancel();
    let mut close = Box::pin(db.close());
    assert!(std::future::poll_fn(|cx| Poll::Ready(close.as_mut().poll(cx).is_pending())).await);
    assert!(db.run_read(|_| Ok(())).await.is_err());
    for release in releases {
        release.send(()).unwrap();
    }
    tokio::time::timeout(Duration::from_secs(10), async {
        for (index, holder) in holders.into_iter().enumerate() {
            assert_eq!(holder.await.unwrap().is_err(), index < 2);
        }
        for read in reads {
            assert_eq!(read.await.unwrap().unwrap(), "committed");
        }
        assert!(matches!(
            cancelled.await.unwrap(),
            Err(AgentError::Cancelled(_))
        ));
        close.await.unwrap();
    })
    .await
    .expect("every accepted read and shutdown must finish after the pool is released");
    assert_eq!(db.reader_connections(), 0);
    let reopened = SqliteStorage::open(directory.join("dimcode.sqlite")).unwrap();
    reopened.close().await.unwrap();
    std::fs::remove_dir_all(directory).unwrap();
}

#[cfg(test)]
#[tokio::test]
async fn an_ordinary_v64_open_does_not_arm_a_migration_lease() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("dimcode.sqlite");
    let existing = SqliteStorage::open(path.clone()).unwrap();
    existing.close().await.unwrap();

    let external = ExternalProgress::testing();
    let (reopened, migrated) = SqliteStorage::open_admitting(
        path,
        None,
        None,
        super::super::OfflineMigration::Allow,
        || Ok(()),
        None,
        super::super::migrate::MigrationProgress::new(Some(external.clone())),
    )
    .unwrap();
    assert!(!migrated);
    assert_eq!(
        external.last(),
        None,
        "opening an existing v64 store must not arm or release a migration lease"
    );
    reopened.close().await.unwrap();
}

#[cfg(test)]
pub(super) type BeforeAdmitHook = Box<dyn FnOnce() + Send>;

#[cfg(test)]
pub(super) type BeforeProvideHook = Box<dyn FnOnce(&SqliteStorage) + Send>;

#[cfg(test)]
type AfterApplyHook = Box<dyn FnOnce() + Send>;

#[cfg(test)]
type CloseBlockerGate = Arc<(Mutex<(bool, bool)>, Condvar)>;

#[cfg(test)]
fn block_on_gate(gate: &CloseBlockerGate) {
    let (lock, cv) = gate.as_ref();
    let mut state = lock.lock().unwrap();
    state.0 = true;
    cv.notify_all();
    while !state.1 {
        state = cv.wait(state).unwrap();
    }
}

#[cfg(test)]
fn wait_for_gate_entry(gate: &CloseBlockerGate, timeout: Duration) -> bool {
    let (lock, cv) = gate.as_ref();
    let (state, _) = cv
        .wait_timeout_while(lock.lock().unwrap(), timeout, |state| !state.0)
        .unwrap();
    state.0
}

#[cfg(test)]
struct HoldOnDrop(CloseBlockerGate);

#[cfg(test)]
impl HoldOnDrop {
    fn keep(&self) -> i64 {
        1
    }
}

#[cfg(test)]
impl Drop for HoldOnDrop {
    fn drop(&mut self) {
        block_on_gate(&self.0);
    }
}

#[cfg(test)]
struct ReleaseOnDrop(CloseBlockerGate);

#[cfg(test)]
impl Drop for ReleaseOnDrop {
    fn drop(&mut self) {
        let (lock, cv) = &*self.0;
        let mut state = lock.lock().unwrap();
        state.1 = true;
        cv.notify_all();
    }
}

#[cfg(test)]
fn close_blocker_gate() -> (CloseBlockerGate, ReleaseOnDrop) {
    let gate = Arc::new((Mutex::new((false, false)), Condvar::new()));
    let release = ReleaseOnDrop(gate.clone());
    (gate, release)
}

#[cfg(test)]
fn install_close_blocker(db: &SqliteStorage, gate: CloseBlockerGate) {
    let hold = HoldOnDrop(gate);
    let guard = db.connection.lock().unwrap();
    let connection = guard.as_ref().unwrap();
    connection
        .create_scalar_function(
            "dim_test_hold_close",
            0,
            rusqlite::functions::FunctionFlags::SQLITE_DETERMINISTIC,
            move |_| Ok(hold.keep()),
        )
        .unwrap();
}

#[cfg(test)]
fn wait_for_close_blocker_entry(gate: &CloseBlockerGate) {
    let (lock, cv) = gate.as_ref();
    let mut state = lock.lock().unwrap();
    while !state.0 {
        state = cv.wait(state).unwrap();
    }
}

#[cfg(test)]
async fn wait_for_database_unlock(canonical: &Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(Ok(lease)) = try_lock_database(canonical) {
            drop(lease);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "once the blocked close unblocks, the thread must finish closing and release the lease"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[cfg(test)]
struct HookedSqliteStoragePlugin {
    inner: SqliteStoragePlugin,
    close_budget: Duration,
    before_admit: Mutex<Option<BeforeAdmitHook>>,
    before_provide: Mutex<Option<BeforeProvideHook>>,
    after_apply: Mutex<Option<AfterApplyHook>>,
    apply_error: Arc<Mutex<Option<String>>>,
}

#[cfg(test)]
impl Plugin for HookedSqliteStoragePlugin {
    type Deps = ();
    fn name(&self) -> &str {
        "SqliteStorage"
    }
    async fn apply(&self, ctx: &Ctx, (): Self::Deps) -> rutis::Result {
        let before_admit = self.before_admit.lock().unwrap().take();
        let before_provide = self.before_provide.lock().unwrap().take();
        let outcome = self
            .inner
            .apply_with_close_budget(ctx, self.close_budget, before_admit, before_provide)
            .await;
        match &outcome {
            Ok(()) => {
                if let Some(after_apply) = self.after_apply.lock().unwrap().take() {
                    after_apply();
                }
            }
            Err(error) => {
                *self.apply_error.lock().unwrap() = Some(error.to_string());
            }
        }
        outcome
    }
}

#[cfg(test)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_storage_within_budget_times_out_while_keeping_the_lease_locked() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("dimcode.sqlite");
    let db = SqliteStorage::open(path.clone()).unwrap();
    let canonical = db.path.clone();

    let (gate, release) = close_blocker_gate();
    install_close_blocker(&db, gate.clone());

    let started = Instant::now();
    let failure = close_storage_within_budget(&canonical, db, Duration::from_millis(200))
        .await
        .expect_err("a blocked close must fail once the cancellation budget expires");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "bounded close must return near its budget: {:?}",
        started.elapsed()
    );
    assert!(
        failure.to_string().contains("cancellation budget"),
        "bounded close timeout must report the cancellation budget: {failure}"
    );
    assert!(
        !failure
            .to_string()
            .contains("the next startup recovers through the cutover journal"),
        "bounded close timeout after store open must not claim cutover journal recovery: {failure}"
    );
    tokio::task::spawn_blocking({
        let gate = gate.clone();
        move || wait_for_close_blocker_entry(&gate)
    })
    .await
    .unwrap();
    assert!(
        matches!(try_lock_database(&canonical).unwrap(), Err(())),
        "the hung close thread must keep the database lease locked until close completes"
    );
    drop(release);
    wait_for_database_unlock(&canonical).await;
}

#[cfg(test)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shutdown_before_provide_bounds_the_registered_close_effect() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("dimcode.sqlite");
    let seed = SqliteStorage::open(path.clone()).unwrap();
    let canonical = seed.path.clone();
    seed.close().await.unwrap();

    let captured_errors = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink_errors = captured_errors.clone();
    let root = Ctx::root_with_sink(
        tokio::runtime::Handle::current(),
        Arc::new(move |error| {
            sink_errors.lock().unwrap().push(error.to_string());
        }),
    );
    let (gate, release) = close_blocker_gate();
    let blocker_gate = gate.clone();
    let (hook_tx, hook_rx) = tokio::sync::oneshot::channel();
    let shutdown_root = root.clone();
    let _plugin = root.plugin(HookedSqliteStoragePlugin {
        inner: SqliteStoragePlugin::new(path),
        close_budget: Duration::from_millis(200),
        before_admit: Mutex::new(None),
        before_provide: Mutex::new(Some(Box::new(move |db| {
            install_close_blocker(db, blocker_gate);
            let _ = hook_tx.send(shutdown_root.shutdown());
        }))),
        after_apply: Mutex::new(None),
        apply_error: Arc::new(Mutex::new(None)),
    });

    let shutdown = tokio::time::timeout(Duration::from_secs(5), hook_rx)
        .await
        .expect("the storage plugin must reach the post-effect pre-provide point")
        .expect("the pre-provide hook must run");

    let started = Instant::now();
    let shutdown_result = match tokio::time::timeout(Duration::from_secs(2), shutdown).await {
        Ok(result) => result,
        Err(_) => {
            drop(release);
            let _ = root.shutdown().await;
            panic!(
                "root shutdown after a failed provide must stay within the cancellation budget instead of waiting unboundedly on close"
            );
        }
    };
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "root shutdown must finish near the cancellation budget: {:?}",
        started.elapsed()
    );
    let mut reported = captured_errors.lock().unwrap().clone();
    if let Err(error) = shutdown_result {
        reported.push(error.to_string());
    }
    assert!(
        reported
            .iter()
            .any(|message| message.contains("cancellation budget")),
        "a blocked close after a failed provide must report the cancellation budget: {reported:?}"
    );
    assert!(
        !reported.iter().any(
            |message| message.contains("the next startup recovers through the cutover journal")
        ),
        "a blocked close after a failed provide must not claim cutover journal recovery: {reported:?}"
    );
    tokio::task::spawn_blocking({
        let gate = gate.clone();
        move || wait_for_close_blocker_entry(&gate)
    })
    .await
    .unwrap();
    assert!(
        matches!(try_lock_database(&canonical).unwrap(), Err(())),
        "the hung close thread must keep the database lease locked until close completes"
    );
    drop(release);
    wait_for_database_unlock(&canonical).await;
}

#[cfg(test)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_published_store_still_uses_unbounded_close_on_normal_shutdown() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("dimcode.sqlite");
    let seed = SqliteStorage::open(path.clone()).unwrap();
    let canonical = seed.path.clone();
    seed.close().await.unwrap();

    let root = Ctx::root().unwrap();
    let (gate, release) = close_blocker_gate();
    let blocker_gate = gate.clone();
    let plugin = root.plugin(HookedSqliteStoragePlugin {
        inner: SqliteStoragePlugin::new(path),
        close_budget: Duration::from_millis(200),
        before_admit: Mutex::new(None),
        before_provide: Mutex::new(Some(Box::new(move |db| {
            install_close_blocker(db, blocker_gate);
        }))),
        after_apply: Mutex::new(None),
        apply_error: Arc::new(Mutex::new(None)),
    });
    (&plugin)
        .await
        .expect("the storage plugin must publish normally when shutdown is not running");
    assert!(
        root.get::<SqliteStorage>().is_some(),
        "a published storage plugin must expose SqliteStorage"
    );

    let shutdown = tokio::spawn(root.shutdown());
    tokio::task::spawn_blocking({
        let gate = gate.clone();
        move || wait_for_close_blocker_entry(&gate)
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert!(
        !shutdown.is_finished(),
        "normal shutdown of a published store must not abort at the startup cancellation budget"
    );
    drop(release);
    tokio::time::timeout(Duration::from_secs(5), shutdown)
        .await
        .expect("normal shutdown must finish once the close unblocks")
        .unwrap()
        .expect("normal shutdown must succeed cleanly after close finishes");
    wait_for_database_unlock(&canonical).await;
}

#[cfg(test)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shutdown_after_apply_before_activation_bounds_the_registered_close_effect() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("dimcode.sqlite");
    let seed = SqliteStorage::open(path.clone()).unwrap();
    let canonical = seed.path.clone();
    seed.close().await.unwrap();

    let captured_errors = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink_errors = captured_errors.clone();
    let root = Ctx::root_with_sink(
        tokio::runtime::Handle::current(),
        Arc::new(move |error| {
            sink_errors.lock().unwrap().push(error.to_string());
        }),
    );
    let (gate, release) = close_blocker_gate();
    let blocker_gate = gate.clone();
    let (hook_tx, hook_rx) = tokio::sync::oneshot::channel();
    let shutdown_root = root.clone();
    let plugin = root.plugin(HookedSqliteStoragePlugin {
        inner: SqliteStoragePlugin::new(path),
        close_budget: Duration::from_millis(200),
        before_admit: Mutex::new(None),
        before_provide: Mutex::new(Some(Box::new(move |db| {
            install_close_blocker(db, blocker_gate);
        }))),
        after_apply: Mutex::new(Some(Box::new(move || {
            let _ = hook_tx.send(shutdown_root.shutdown());
        }))),
        apply_error: Arc::new(Mutex::new(None)),
    });

    let shutdown = tokio::time::timeout(Duration::from_secs(5), hook_rx)
        .await
        .expect("the storage plugin must reach the post-apply pre-activation point")
        .expect("the post-apply hook must run");

    let started = Instant::now();
    let shutdown_result = match tokio::time::timeout(Duration::from_secs(2), shutdown).await {
        Ok(result) => result,
        Err(_) => {
            drop(release);
            let _ = root.shutdown().await;
            panic!(
                "root shutdown after apply returned Ok before activation must stay within the cancellation budget instead of waiting unboundedly on close"
            );
        }
    };
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "root shutdown must finish near the cancellation budget: {:?}",
        started.elapsed()
    );
    assert_eq!(
        plugin.state().state,
        FiberState::Disposed,
        "a plugin closed before activation must unload to Disposed"
    );
    assert!(
        root.get::<SqliteStorage>().is_none(),
        "a plugin closed before activation must not leave SqliteStorage available"
    );
    let mut reported = captured_errors.lock().unwrap().clone();
    if let Err(error) = shutdown_result {
        reported.push(error.to_string());
    }
    assert!(
        reported
            .iter()
            .any(|message| message.contains("cancellation budget")),
        "a blocked close after post-apply pre-activation shutdown must report the cancellation budget: {reported:?}"
    );
    assert!(
        !reported.iter().any(
            |message| message.contains("the next startup recovers through the cutover journal")
        ),
        "a blocked close after post-apply pre-activation shutdown must not claim cutover journal recovery: {reported:?}"
    );
    tokio::task::spawn_blocking({
        let gate = gate.clone();
        move || wait_for_close_blocker_entry(&gate)
    })
    .await
    .unwrap();
    assert!(
        matches!(try_lock_database(&canonical).unwrap(), Err(())),
        "the hung close thread must keep the database lease locked until close completes"
    );
    drop(release);
    wait_for_database_unlock(&canonical).await;
}

#[cfg(test)]
fn create_empty_v61_store(path: &Path) {
    let connection = Connection::open(path).unwrap();
    functions(&connection).unwrap();
    let entries = schema_of(LEGACY_V61_FORMAT);
    for (_, sql) in entries
        .iter()
        .filter(|(_, sql)| sql.starts_with("CREATE TABLE "))
    {
        connection.execute_batch(sql).unwrap();
    }
    for (_, sql) in entries
        .iter()
        .filter(|(_, sql)| !sql.starts_with("CREATE TABLE "))
    {
        connection.execute_batch(sql).unwrap();
    }
    connection
        .execute(
            "INSERT INTO agent_store_format VALUES (?1)",
            [LEGACY_V61_FORMAT],
        )
        .unwrap();
    connection.close().unwrap();
}

#[cfg(test)]
async fn run_open_timeout_case(
    path: PathBuf,
    canonical: &Path,
    migration_fault: Option<fn(&str) -> Result<()>>,
    before_admit: Option<BeforeAdmitHook>,
    gate: CloseBlockerGate,
    release: ReleaseOnDrop,
) -> String {
    let apply_error = Arc::new(Mutex::new(None));
    let root = Ctx::root_with_sink(tokio::runtime::Handle::current(), Arc::new(|_| {}));
    let mut inner = SqliteStoragePlugin::new(path);
    inner.migration_fault = migration_fault;
    let _plugin = root.plugin(HookedSqliteStoragePlugin {
        inner,
        close_budget: Duration::from_millis(200),
        before_admit: Mutex::new(before_admit),
        before_provide: Mutex::new(None),
        after_apply: Mutex::new(None),
        apply_error: apply_error.clone(),
    });

    let entered = tokio::task::spawn_blocking({
        let gate = gate.clone();
        move || wait_for_gate_entry(&gate, Duration::from_secs(5))
    })
    .await
    .unwrap();
    if !entered {
        drop(release);
        let _ = root.shutdown().await;
        let error = apply_error.lock().unwrap().clone();
        panic!("the store open thread never reached the stall point: {error:?}");
    }

    let started = Instant::now();
    if tokio::time::timeout(Duration::from_secs(2), root.shutdown())
        .await
        .is_err()
    {
        drop(release);
        let _ = root.shutdown().await;
        panic!("root shutdown during a blocked open must stay within the cancellation budget");
    }
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "root shutdown must finish near the cancellation budget: {:?}",
        started.elapsed()
    );
    let failure = apply_error
        .lock()
        .unwrap()
        .clone()
        .expect("a blocked store open must return an error from apply");
    assert!(
        matches!(try_lock_database(canonical).unwrap(), Err(())),
        "the stalled open thread must keep the database lease locked until it exits"
    );
    drop(release);
    wait_for_database_unlock(canonical).await;
    failure
}

#[cfg(test)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_non_migrating_open_timeout_omits_the_cutover_journal_note() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("dimcode.sqlite");
    let seed = SqliteStorage::open(path.clone()).unwrap();
    let canonical = seed.path.clone();
    seed.close().await.unwrap();

    let (gate, release) = close_blocker_gate();
    let blocker_gate = gate.clone();
    let failure = run_open_timeout_case(
        path,
        &canonical,
        None,
        Some(Box::new(move || block_on_gate(&blocker_gate))),
        gate,
        release,
    )
    .await;
    assert!(
        failure.contains("the store open kept the database locked")
            && failure.contains("cancellation budget"),
        "a blocked non-migrating open must report the cancellation budget: {failure}"
    );
    assert!(
        !failure.contains("the next startup recovers through the cutover journal"),
        "a blocked non-migrating open must not claim cutover journal recovery: {failure}"
    );
}

#[cfg(test)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cutover_open_timeout_reports_journal_recovery_only_while_cutover_is_pending() {
    static CUTOVER_OPEN_STALL: Mutex<Option<(&'static str, CloseBlockerGate)>> = Mutex::new(None);

    struct ResetCutoverOpenStall;
    impl Drop for ResetCutoverOpenStall {
        fn drop(&mut self) {
            *CUTOVER_OPEN_STALL.lock().unwrap() = None;
        }
    }

    fn stall_at_cutover_stage(stage: &str) -> Result<()> {
        let gate = {
            let slot = CUTOVER_OPEN_STALL.lock().unwrap();
            slot.as_ref()
                .filter(|(target, _)| *target == stage)
                .map(|(_, gate)| gate.clone())
        };
        if let Some(gate) = gate {
            block_on_gate(&gate);
        }
        Ok(())
    }

    let _reset = ResetCutoverOpenStall;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("dimcode.sqlite");
    create_empty_v61_store(&path);
    let canonical = path.canonicalize().unwrap();

    let (gate, release) = close_blocker_gate();
    *CUTOVER_OPEN_STALL.lock().unwrap() = Some(("after_commit_marker", gate.clone()));
    let after_commit_failure = run_open_timeout_case(
        path.clone(),
        &canonical,
        Some(stall_at_cutover_stage),
        None,
        gate,
        release,
    )
    .await;
    *CUTOVER_OPEN_STALL.lock().unwrap() = None;
    assert!(
        after_commit_failure.contains("the store open kept the database locked")
            && after_commit_failure.contains("cancellation budget"),
        "a timeout after writing the cutover journal must report the cancellation budget: {after_commit_failure}"
    );
    assert!(
        after_commit_failure.contains("the next startup recovers through the cutover journal"),
        "a timeout after writing the cutover journal must report cutover journal recovery: {after_commit_failure}"
    );
    assert!(
        super::super::migrate::commit_path(&canonical).is_file(),
        "the cutover journal must remain on disk for the next startup"
    );

    let (gate, release) = close_blocker_gate();
    *CUTOVER_OPEN_STALL.lock().unwrap() = Some(("after_remove_wal", gate.clone()));
    let recovery_failure = run_open_timeout_case(
        path.clone(),
        &canonical,
        Some(stall_at_cutover_stage),
        None,
        gate,
        release,
    )
    .await;
    *CUTOVER_OPEN_STALL.lock().unwrap() = None;
    assert!(
        recovery_failure.contains("the store open kept the database locked")
            && recovery_failure.contains("cancellation budget"),
        "a timeout while recovering a pending cutover journal must report the cancellation budget: {recovery_failure}"
    );
    assert!(
        recovery_failure.contains("the next startup recovers through the cutover journal"),
        "a timeout while recovering a pending cutover journal must report cutover journal recovery: {recovery_failure}"
    );
    assert!(
        super::super::migrate::commit_path(&canonical).is_file(),
        "the cutover journal must still remain on disk after an interrupted recovery"
    );

    let (gate, release) = close_blocker_gate();
    let blocker_gate = gate.clone();
    let post_cutover_failure = run_open_timeout_case(
        path.clone(),
        &canonical,
        None,
        Some(Box::new(move || block_on_gate(&blocker_gate))),
        gate,
        release,
    )
    .await;
    assert!(
        !super::super::migrate::commit_path(&canonical).exists(),
        "finishing cutover must remove the cutover journal before opening the upgraded store"
    );
    assert!(
        post_cutover_failure.contains("the store open kept the database locked")
            && post_cutover_failure.contains("cancellation budget"),
        "a post-cutover open timeout must still report the cancellation budget: {post_cutover_failure}"
    );
    assert!(
        !post_cutover_failure.contains("the next startup recovers through the cutover journal"),
        "a timeout after the cutover journal is removed must not claim cutover journal recovery: {post_cutover_failure}"
    );

    let reopened = SqliteStorage::open(path).expect("the migrated store must open cleanly");
    reopened.close().await.unwrap();
}

#[cfg(test)]
#[tokio::test]
async fn sweep_stale_failure_notes_removes_only_aged_genuine_dead_pid_notes() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("history.sqlite");
    let seed = SqliteStorage::open(db.clone()).unwrap();
    seed.close().await.unwrap();

    let backdate = |file: &Path| {
        let opened = std::fs::OpenOptions::new().write(true).open(file).unwrap();
        opened
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(120))
            .unwrap();
    };
    let make_private = |file: &Path| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        #[cfg(not(unix))]
        let _ = file;
    };

    let unrelated_suffix = directory
        .path()
        .join("history.sqlite.startup.failure.backup");
    std::fs::write(&unrelated_suffix, b"precious backup").unwrap();
    make_private(&unrelated_suffix);
    backdate(&unrelated_suffix);

    let dead_pid = |fallback: u32| -> u32 {
        #[cfg(unix)]
        {
            let _ = fallback;
            let mut gone = std::process::Command::new("true").spawn().unwrap();
            let pid = gone.id();
            gone.wait().unwrap();
            pid
        }
        #[cfg(not(unix))]
        {
            fallback
        }
    };
    let dead_pid_aged = dead_pid(u32::MAX - 1);
    let dead_pid_other = dead_pid(u32::MAX - 2);
    let dead_pid_fresh = dead_pid(u32::MAX - 3);

    let unrelated_numeric = startup_failure_note_path(&db, dead_pid_other);
    std::fs::write(
        &unrelated_numeric,
        b"not a startup failure header\nkeep me\n",
    )
    .unwrap();
    make_private(&unrelated_numeric);
    backdate(&unrelated_numeric);

    let fresh_genuine = startup_failure_note_path(&db, dead_pid_fresh);
    std::fs::write(
        &fresh_genuine,
        format!("dimcode-startup-failure v1 pid={dead_pid_fresh}\nCannot open native store.\n"),
    )
    .unwrap();
    make_private(&fresh_genuine);

    let aged_genuine = startup_failure_note_path(&db, dead_pid_aged);
    std::fs::write(
        &aged_genuine,
        format!("dimcode-startup-failure v1 pid={dead_pid_aged}\nCannot open native store.\n"),
    )
    .unwrap();
    make_private(&aged_genuine);
    backdate(&aged_genuine);

    let reopened = SqliteStorage::open(db.clone()).unwrap();
    reopened.close().await.unwrap();

    assert_eq!(
        std::fs::read(&unrelated_suffix).unwrap(),
        b"precious backup",
        "non-numeric sibling sharing the failure prefix must survive normal store open"
    );
    assert_eq!(
        std::fs::read(&unrelated_numeric).unwrap(),
        b"not a startup failure header\nkeep me\n",
        "aged numeric sibling without the failure header must survive normal store open"
    );
    assert!(
        fresh_genuine.is_file(),
        "fresh genuine failure note must survive so a parent CLI can consume its child diagnostic"
    );
    assert!(
        !aged_genuine.exists(),
        "aged genuine failure note from an exited process must be cleaned up on store open"
    );
}

#[cfg(test)]
#[tokio::test]
async fn failed_fresh_and_resumed_cutover_retire_shared_progress_before_releasing_lease() {
    static ACTIVE_FAULT: Mutex<Option<(&'static str, PathBuf, &'static str, bool)>> =
        Mutex::new(None);

    fn fail_after_visible_heartbeat(stage: &str) -> Result<()> {
        let mut guard = ACTIVE_FAULT.lock().unwrap();
        let Some((expected_stage, canonical, detail, saw_visible)) = guard.as_mut() else {
            return Ok(());
        };
        if stage != *expected_stage {
            return Ok(());
        }
        let note = startup_note_path(canonical);
        let expected_pid = format!("dimcode-startup-progress v1 pid={}", std::process::id());
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Some(text) = read_note(&note)
                && text.starts_with(&expected_pid)
            {
                *saw_visible = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            *saw_visible,
            "shared progress note must be visible before {expected_stage} fails"
        );
        assert!(
            matches!(try_lock_database(canonical).unwrap(), Err(())),
            "database lease must stay held while shared progress is visible at {expected_stage}"
        );
        Err(storage(*detail))
    }

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("history.sqlite");
    create_empty_v61_store(&path);
    let canonical = path.canonicalize().unwrap();
    let shared_note = startup_note_path(&canonical);
    let failure_note = startup_failure_note_path(&canonical, std::process::id());
    let commit_file = super::super::migrate::commit_path(&canonical);

    *ACTIVE_FAULT.lock().unwrap() = Some((
        "after_commit_marker",
        canonical.clone(),
        "injected fresh cutover failure",
        false,
    ));
    let fresh = SqliteStorage::open_admitting(
        path.clone(),
        None,
        None,
        super::super::OfflineMigration::Allow,
        || Ok(()),
        Some(fail_after_visible_heartbeat),
        super::super::migrate::MigrationProgress::new(None),
    );
    let saw_fresh = ACTIVE_FAULT
        .lock()
        .unwrap()
        .take()
        .map(|(_, _, _, saw)| saw)
        .unwrap_or(false);
    assert!(fresh.is_err(), "fresh cutover fault must return an error");
    assert!(
        saw_fresh,
        "fresh cutover test must observe a visible heartbeat before failing"
    );
    assert!(
        !shared_note.exists(),
        "failed fresh cutover must retire shared progress before releasing the lease"
    );
    assert!(
        commit_file.is_file(),
        "failed fresh cutover must keep the recovery journal intact"
    );
    let fresh_diag = read_note(&failure_note).expect("per-pid diagnostic must stay readable");
    assert!(
        fresh_diag.contains("injected fresh cutover failure"),
        "per-pid diagnostic must preserve fresh cutover failure detail: {fresh_diag}"
    );
    let lease = try_lock_database(&canonical)
        .unwrap()
        .expect("lease must be released after retiring shared progress");
    drop(lease);

    *ACTIVE_FAULT.lock().unwrap() = Some((
        "after_remove_wal",
        canonical.clone(),
        "injected resumed cutover failure",
        false,
    ));
    let resumed = SqliteStorage::open_admitting(
        path.clone(),
        None,
        None,
        super::super::OfflineMigration::Allow,
        || Ok(()),
        Some(fail_after_visible_heartbeat),
        super::super::migrate::MigrationProgress::new(None),
    );
    let saw_resumed = ACTIVE_FAULT
        .lock()
        .unwrap()
        .take()
        .map(|(_, _, _, saw)| saw)
        .unwrap_or(false);
    assert!(
        resumed.is_err(),
        "resumed cutover fault must return an error"
    );
    assert!(
        saw_resumed,
        "resumed cutover test must observe a visible heartbeat before failing"
    );
    assert!(
        !shared_note.exists(),
        "failed resumed cutover must retire shared progress before releasing the lease"
    );
    assert!(
        commit_file.is_file(),
        "failed resumed cutover must keep the recovery journal intact"
    );
    let resumed_diag = read_note(&failure_note)
        .expect("per-pid diagnostic must stay readable after resumed error");
    assert!(
        resumed_diag.contains("injected resumed cutover failure"),
        "per-pid diagnostic must preserve resumed cutover failure detail: {resumed_diag}"
    );
    let lease = try_lock_database(&canonical)
        .unwrap()
        .expect("lease must be released after resumed failure retires shared progress");
    drop(lease);

    let recovered =
        SqliteStorage::open(path).expect("subsequent open must recover while prior opener lives");
    assert!(
        !commit_file.exists(),
        "successful recovery must retire the recovery journal"
    );
    assert!(!shared_note.exists());
    recovered.close().await.unwrap();
}
