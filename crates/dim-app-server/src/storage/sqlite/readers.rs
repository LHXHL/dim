use super::*;

pub(in crate::storage) const READ_CONNECTIONS: usize = 4;
pub(in crate::storage) struct Readers {
    pub(super) state: Mutex<ReaderState>,
    available: Condvar,
    pub(super) demand: bool,
}
pub(in crate::storage) struct ReaderState {
    pub(super) idle: Vec<Connection>,
    pub(super) open: usize,
    pub(super) running: usize,
}
pub(in crate::storage) struct ReaderLease<'a> {
    readers: &'a Readers,
    connection: Option<Connection>,
}
impl Drop for ReaderLease<'_> {
    fn drop(&mut self) {
        let mut state = self
            .readers
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        state.running -= 1;
        if let Some(connection) = self.connection.take() {
            state.idle.push(connection);
        }
        if state.running == 0 {
            while state.idle.len() > 1 {
                close_reader(state.idle.pop().unwrap());
                state.open -= 1;
            }
        }
        self.readers.available.notify_one();
    }
}
impl Readers {
    pub(in crate::storage) fn demand() -> Self {
        Self {
            state: Mutex::new(ReaderState {
                idle: Vec::new(),
                open: 0,
                running: 0,
            }),
            available: Condvar::new(),
            demand: true,
        }
    }
    pub(in crate::storage) fn none() -> Self {
        Self {
            state: Mutex::new(ReaderState {
                idle: Vec::new(),
                open: 0,
                running: 0,
            }),
            available: Condvar::new(),
            demand: false,
        }
    }
    pub(in crate::storage) fn run<T>(
        &self,
        path: &Path,
        operation: impl FnOnce(&mut Connection) -> Result<T>,
    ) -> Result<T> {
        let mut lease = ReaderLease {
            readers: self,
            connection: None,
        };
        lease.connection = Some(self.acquire(path)?);
        operation(
            lease
                .connection
                .as_mut()
                .expect("a reader was acquired above"),
        )
    }
    pub(in crate::storage) fn acquire(&self, path: &Path) -> Result<Connection> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.running += 1;
        loop {
            if let Some(connection) = state.idle.pop() {
                return Ok(connection);
            }
            if state.open < READ_CONNECTIONS {
                state.open += 1;
                drop(state);
                return match reader_connection(path) {
                    Ok(connection) => Ok(connection),
                    Err(error) => {
                        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                        state.open -= 1;
                        Err(error)
                    }
                };
            }
            state = self
                .available
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
    #[cfg(feature = "testing")]
    pub(in crate::storage) fn live(&self) -> usize {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.open
    }
}
pub(in crate::storage) fn reader_connection(path: &Path) -> Result<Connection> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(storage)?;
    connection
        .busy_timeout(Duration::from_secs(5))
        .map_err(storage)?;
    connection
        .pragma_update(None, "cache_size", -READER_CACHE_KIB)
        .map_err(storage)?;
    functions(&connection)?;
    Ok(connection)
}
pub(in crate::storage) fn close_reader(connection: Connection) {
    if let Err((_, failure)) = connection.close() {
        tracing::error!(phase = "reader", %failure, "storage.transaction");
    }
}
pub(in crate::storage) fn busy(retries: i32) -> bool {
    if retries >= 5000 {
        return false;
    }
    std::thread::sleep(Duration::from_millis(1));
    true
}
pub(in crate::storage) fn functions(connection: &Connection) -> Result<()> {
    connection
        .create_scalar_function(
            "catalog_fold",
            1,
            rusqlite::functions::FunctionFlags::SQLITE_DETERMINISTIC
                | rusqlite::functions::FunctionFlags::SQLITE_UTF8,
            |ctx| {
                Ok(ctx
                    .get::<Option<String>>(0)?
                    .map(|text| text.to_lowercase()))
            },
        )
        .map_err(storage)?;
    super::super::compact::register_functions(connection)?;
    super::super::query::register(connection)
}
pub(in crate::storage) struct Admission {
    pub(super) closed: bool,
    pub(super) running: usize,
    pub(super) lease: Option<DatabaseLease>,
}
pub(in crate::storage) fn interrupted_cutover(path: &Path) -> AgentError {
    storage(format!(
        "native store at {} has an interrupted offline migration cutover; run `dimcode daemon migrate` to complete recovery",
        path.display()
    ))
}

pub struct DatabaseLease(pub(super) File);

impl DatabaseLease {
    pub fn try_acquire_existing(path: &Path) -> Result<Option<(PathBuf, Self)>> {
        let target = path.canonicalize().map_err(storage)?;
        let Ok(lease) = try_lock_database(&target)? else {
            return Ok(None);
        };
        if path != target && super::super::migrate::has_pending_cutover(path) {
            return Err(interrupted_cutover(path));
        }
        Ok(Some((target, lease)))
    }
}

impl Drop for DatabaseLease {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}
pub(in crate::storage) fn try_lock_database(
    path: &Path,
) -> Result<std::result::Result<DatabaseLease, ()>> {
    match try_acquire_database_lease(path)? {
        Ok(lease) => Ok(Ok(lease)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(Err(())),
        Err(std::fs::TryLockError::Error(error)) => Err(storage(error)),
    }
}
pub(in crate::storage) fn try_acquire_database_lease(
    path: &Path,
) -> Result<std::result::Result<DatabaseLease, std::fs::TryLockError>> {
    let mut lock_path = path.as_os_str().to_os_string();
    lock_path.push(".lock");
    let admission = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)
        .map_err(storage)?;
    Ok(admission.try_lock().map(|()| DatabaseLease(admission)))
}
pub(in crate::storage) struct Operation(pub(super) Arc<SqliteStorage>);
impl Drop for Operation {
    fn drop(&mut self) {
        let mut admission = self.0.admission.lock().unwrap();
        admission.running -= 1;
        if admission.running == 0 {
            self.0.idle.notify_waiters();
        }
    }
}
