use super::*;
use tokio::time::Instant;

#[derive(Clone, Copy)]
pub(in crate::storage) struct UpgradeNote {
    pid: u32,
    from: u32,
    to: u32,
}

pub(in crate::storage) enum StartupFailure {
    Newer {
        marker: i64,
    },
    MigrationRequired {
        from: u32,
        bytes: u64,
        free_bytes_needed: u64,
    },
    MigrationFailed {
        detail: String,
        from: Option<u32>,
        backup: Option<std::path::PathBuf>,
    },
    Mismatched {
        schema: u32,
        marker: Option<i64>,
    },
    Unrecognized {
        marker: Option<i64>,
    },
    TooOld {
        marker: i64,
    },
    Owned {
        upgrade: Option<UpgradeNote>,
    },
}
impl StartupFailure {
    pub(in crate::storage) fn note(&self, path: &std::path::Path) -> String {
        let path = path.display();
        let body = match self {
            Self::Newer { marker } => format!(
                "Cannot open native store {path}.\n  Store format: v{marker}\n  Daemon format: v{FORMAT}\n  This daemon cannot read the store. Existing data was preserved.\n  Run a build supporting v{marker}, or use --home PATH for a separate environment."
            ),
            Self::MigrationRequired {
                from,
                bytes,
                free_bytes_needed,
            } => format!(
                "The native store needs an offline upgrade from v{from} to v{FORMAT}.\n  Store: {path}\n  Store size: {bytes} bytes (database and WAL).\n  Free space needed: about {free_bytes_needed} bytes for the rewrite and backup.\n  Large stores can take several minutes or longer, depending on disk speed."
            ),
            Self::MigrationFailed {
                detail,
                from,
                backup,
            } => {
                let preserved = match (from, backup) {
                    (_, Some(backup)) => {
                        format!("The pre-migration copy is kept at {}.", backup.display())
                    }
                    (Some(_), None) => {
                        format!("The store at {path} was left exactly as it was.")
                    }
                    (None, None) => "Existing data is still beside the store.".to_owned(),
                };
                format!(
                    "Cannot open native store {path}.\n  Daemon format: v{FORMAT}\n  The automatic format migration did not finish, so the daemon did not start.\n  Migration error: {detail}\n  {preserved}\n  Fix the cause and start again, or use --home PATH for a separate environment."
                )
            }
            Self::Mismatched { schema, marker } => {
                let store = match marker {
                    Some(marker) => format!("v{marker} (schema is v{schema})"),
                    None => format!("v{schema} (format marker is missing or ambiguous)"),
                };
                format!(
                    "Cannot open native store {path}.\n  Store format: {store}\n  Daemon format: v{FORMAT}\n  The store's format marker and schema disagree. Existing data was preserved.\n  Use the build that wrote this store, or use --home PATH for a separate environment."
                )
            }
            Self::Unrecognized { marker } => {
                let store = match marker {
                    Some(marker) => format!("v{marker} (unrecognized schema)"),
                    None => "unrecognized".to_owned(),
                };
                format!(
                    "Cannot open native store {path}.\n  Store format: {store}\n  Daemon format: v{FORMAT}\n  The store is not a format this daemon recognizes. Existing data was preserved.\n  Use the build that wrote this store, or use --home PATH for a separate environment."
                )
            }
            Self::TooOld { marker } => format!(
                "Cannot open native store {path}.\n  Store format: v{marker} (no longer read by this daemon)\n  Daemon format: v{FORMAT}\n  This daemon cannot read the store. Existing data was preserved.\n  Use a build that reads v{marker}, or use --home PATH for a separate environment."
            ),
            Self::Owned {
                upgrade: Some(upgrade),
            } => format!(
                "Cannot open native store {path}.\n  Another dimcode-server (pid {}) is upgrading it from format v{} to v{}.\n  The store stays with that process until the upgrade finishes; wait for it, then run the command again.",
                upgrade.pid, upgrade.from, upgrade.to
            ),
            Self::Owned { upgrade: None } => format!(
                "Cannot open native store {path}.\n  Another dimcode-server is using the store.\n  Wait for it to finish, then run the command again."
            ),
        };
        let mut note = format!(
            "dimcode-startup-failure v1 pid={}\n{body}",
            std::process::id()
        );
        use std::fmt::Write as _;
        match self {
            Self::Newer { marker } => {
                let _ = write!(note, "\nstore-newer found={marker} supported={FORMAT}");
            }
            Self::MigrationRequired { from, .. } => {
                let _ = write!(note, "\nstore-migration-required from={from}");
            }
            _ => {}
        }
        note
    }
}

pub(in crate::storage) fn startup_note_path(path: &std::path::Path) -> PathBuf {
    let mut note = path.as_os_str().to_os_string();
    note.push(".startup");
    PathBuf::from(note)
}

pub(in crate::storage) fn startup_failure_note_path(path: &std::path::Path, pid: u32) -> PathBuf {
    let mut note = startup_note_path(path).into_os_string();
    note.push(format!(".failure.{pid}"));
    PathBuf::from(note)
}

pub(in crate::storage) fn single_marker(markers: &[i64]) -> Option<i64> {
    (markers.len() == 1).then(|| markers[0])
}

pub(in crate::storage) fn write_note(target: &Path, note: &str) {
    let temp = target.with_file_name(format!(
        "{}.{}.tmp",
        target
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("dimcode.sqlite.startup"),
        uuid::Uuid::new_v4()
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let written = options.open(&temp).and_then(|mut file| {
        file.write_all(note.as_bytes())?;
        drop(file);
        #[cfg(windows)]
        let _ = std::fs::remove_file(target);
        std::fs::rename(&temp, target)
    });
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
}

pub(in crate::storage) fn write_startup_failure(path: &std::path::Path, failure: StartupFailure) {
    write_note(
        &startup_failure_note_path(path, std::process::id()),
        &failure.note(path),
    );
}

pub(in crate::storage) fn owned_database_error(
    path: &std::path::Path,
    upgrade: Option<UpgradeNote>,
) -> AgentError {
    match upgrade {
        Some(upgrade) => storage(format!(
            "another process owns the SQLite database: {} (dimcode-server pid {} is upgrading it from format v{} to v{})",
            path.display(),
            upgrade.pid,
            upgrade.from,
            upgrade.to
        )),
        None => storage(format!(
            "another process owns the SQLite database: {}",
            path.display()
        )),
    }
}

pub(in crate::storage) const STALE_FAILURE_NOTE_AGE: Duration = Duration::from_secs(60);

pub(in crate::storage) fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            return false;
        };
        // SAFETY: kill with signal 0 only checks process existence and does not send a signal.
        let result = unsafe { libc::kill(pid, 0) };
        result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED};
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        // SAFETY: OpenProcess queries an existing process handle without mutating process state.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return std::io::Error::last_os_error().raw_os_error()
                == Some(ERROR_ACCESS_DENIED as i32);
        }
        // SAFETY: handle is a non-null process handle returned by OpenProcess above.
        unsafe { CloseHandle(handle) };
        true
    }
}

pub(in crate::storage) fn parse_failure_note_pid(file_name: &str, prefix: &str) -> Option<u32> {
    let suffix = file_name.strip_prefix(prefix)?;
    if suffix.is_empty() || !suffix.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let pid: u32 = suffix.parse().ok()?;
    (pid != 0 && pid.to_string() == suffix).then_some(pid)
}

pub(in crate::storage) fn is_genuine_failure_note(path: &std::path::Path, pid: u32) -> bool {
    let Some(text) = read_note(path) else {
        return false;
    };
    let Some((header, _)) = text.split_once('\n') else {
        return false;
    };
    header == format!("dimcode-startup-failure v1 pid={pid}")
}

pub(in crate::storage) fn sweep_stale_failure_notes(path: &std::path::Path) {
    let self_pid = std::process::id();
    let self_note = startup_failure_note_path(path, self_pid);
    if is_genuine_failure_note(&self_note, self_pid) {
        let _ = std::fs::remove_file(&self_note);
    }
    let Some(parent) = path.parent() else {
        return;
    };
    let Some(prefix) = startup_note_path(path)
        .file_name()
        .and_then(|name| name.to_str())
        .map(|name| format!("{name}.failure."))
    else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name
            .to_str()
            .and_then(|name| parse_failure_note_pid(name, &prefix))
        else {
            continue;
        };
        if pid == self_pid || pid_alive(pid) {
            continue;
        }
        let entry_path = entry.path();
        let aged = std::fs::symlink_metadata(&entry_path)
            .ok()
            .filter(|meta| meta.is_file())
            .and_then(|meta| meta.modified().ok())
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age >= STALE_FAILURE_NOTE_AGE);
        if aged && is_genuine_failure_note(&entry_path, pid) {
            let _ = std::fs::remove_file(&entry_path);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::storage) enum UpgradeStage {
    Images,
    Index,
    Verify,
}
impl UpgradeStage {
    pub(in crate::storage) fn as_str(self) -> &'static str {
        match self {
            Self::Images => "images",
            Self::Index => "index",
            Self::Verify => "verify",
        }
    }
}

pub(in crate::storage) fn write_startup_progress(
    path: &std::path::Path,
    from: u32,
    to: u32,
    counter: u64,
    stage: UpgradeStage,
) {
    write_note(
        &startup_note_path(path),
        &format!(
            "dimcode-startup-progress v1 pid={}\nstore-upgrade from={from} to={to} progress={counter} stage={}\n",
            std::process::id(),
            stage.as_str()
        ),
    );
}

pub(crate) struct AssemblyProgress {
    note: PathBuf,
    handle: tokio::runtime::Handle,
    state: Mutex<AssemblyNote>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::storage) enum AssemblyPhase {
    Pending,
    Active,
    Stopped,
}

pub(in crate::storage) struct AssemblyNote {
    phase: AssemblyPhase,
    counter: u64,
    written: u64,
    last_write: Option<Instant>,
    trailing: bool,
}

pub(in crate::storage) const ASSEMBLY_REPORT_INTERVAL: Duration = Duration::from_millis(500);

#[cfg(feature = "testing")]
pub fn assembly_report_interval() -> Duration {
    ASSEMBLY_REPORT_INTERVAL
}

impl AssemblyProgress {
    pub(crate) fn new(database: &Path, handle: tokio::runtime::Handle) -> Self {
        let resolved = database.canonicalize();
        let database = resolved.as_deref().unwrap_or(database);
        Self {
            note: startup_note_path(database),
            handle,
            state: Mutex::new(AssemblyNote {
                phase: AssemblyPhase::Pending,
                counter: 0,
                written: 0,
                last_write: None,
                trailing: false,
            }),
        }
    }

    pub(crate) fn store_opened(&self, migrated: bool) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.phase == AssemblyPhase::Pending {
            state.phase = AssemblyPhase::Active;
            if migrated {
                state.counter += 1;
                state.written = state.counter;
                state.last_write = Some(Instant::now());
                write_assembly_note(&self.note, state.written);
            }
        }
    }

    pub(crate) fn progress(self: &Arc<Self>) {
        let now = Instant::now();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.phase != AssemblyPhase::Active {
            return;
        }
        state.counter += 1;
        let due = state
            .last_write
            .is_none_or(|last| now.duration_since(last) >= ASSEMBLY_REPORT_INTERVAL);
        if due {
            state.written = state.counter;
            state.last_write = Some(now);
            write_assembly_note(&self.note, state.written);
        } else if !state.trailing {
            state.trailing = true;
            let wake =
                state.last_write.expect("not due only after a write") + ASSEMBLY_REPORT_INTERVAL;
            let this = self.clone();
            self.handle
                .spawn(async move { this.trailing_write(wake).await });
        }
    }

    pub(in crate::storage) async fn trailing_write(self: Arc<Self>, mut wake: Instant) {
        loop {
            tokio::time::sleep_until(wake).await;
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if state.phase != AssemblyPhase::Active {
                state.trailing = false;
                return;
            }
            let Some(last) = state.last_write else {
                state.trailing = false;
                return;
            };
            let due = last + ASSEMBLY_REPORT_INTERVAL;
            if Instant::now() < due {
                wake = due;
                drop(state);
                continue;
            }
            if state.counter > state.written {
                state.written = state.counter;
                state.last_write = Some(Instant::now());
                write_assembly_note(&self.note, state.written);
            }
            state.trailing = false;
            return;
        }
    }

    pub(crate) fn finish(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.phase = AssemblyPhase::Stopped;
        let _ = std::fs::remove_file(&self.note);
    }

    pub(crate) fn stop(&self) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .phase = AssemblyPhase::Stopped;
    }
}

pub(in crate::storage) fn write_assembly_note(path: &Path, counter: u64) {
    write_note(
        path,
        &format!(
            "dimcode-startup-progress v1 pid={}\nassembly progress={counter}\n",
            std::process::id()
        ),
    );
}

pub(in crate::storage) fn read_note(path: &std::path::Path) -> Option<String> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > 16 * 1024 {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.mode() & 0o077 != 0 || metadata.uid() != unsafe { libc::geteuid() } {
            return None;
        }
    }
    String::from_utf8(std::fs::read(path).ok()?).ok()
}

pub(in crate::storage) fn upgrade_note(path: &std::path::Path) -> Option<UpgradeNote> {
    let text = read_note(&startup_note_path(path))?;
    let (header, body) = text.split_once('\n')?;
    let pid = header
        .strip_prefix("dimcode-startup-progress v1 pid=")?
        .parse()
        .ok()?;
    let mut fields = body.lines().next()?.split_whitespace();
    if fields.next()? != "store-upgrade" {
        return None;
    }
    let (mut from, mut to) = (None, None);
    for field in fields {
        let (name, value) = field.split_once('=')?;
        match name {
            "from" => from = Some(value.parse().ok()?),
            "to" => to = Some(value.parse().ok()?),
            _ => {}
        }
    }
    Some(UpgradeNote {
        pid,
        from: from?,
        to: to?,
    })
}

#[derive(Clone)]
pub(crate) struct LaunchKeyInput {
    pub launch_id: String,
    pub fingerprint: String,
    pub policy: String,
    pub worktree: Option<String>,
    pub reserved_at_ms: i64,
}

pub(crate) struct LaunchKeyRecord {
    pub launch_id: String,
    pub fingerprint: String,
    pub session_id: Option<String>,
    pub policy: Option<String>,
    pub worktree: Option<String>,
    pub published: bool,
    pub created_at_ms: i64,
}

#[expect(
    clippy::too_many_arguments,
    reason = "the record carries the creation transaction fields"
)]
pub(in crate::storage) fn record_launch_key(
    connection: &Connection,
    launch_id: &str,
    fingerprint: &str,
    session_id: &str,
    policy: &str,
    worktree: Option<&str>,
    reserved_at_ms: i64,
    now_ms: i64,
) -> Result<()> {
    let changed = connection
        .execute(
            "INSERT INTO session_launch_keys \
             (launch_id, fingerprint, session_id, policy, worktree, created_at_ms) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
             ON CONFLICT(launch_id) DO UPDATE SET session_id=excluded.session_id, \
             fingerprint=excluded.fingerprint, policy=excluded.policy, worktree=excluded.worktree \
             WHERE session_launch_keys.session_id IS NULL \
             AND session_launch_keys.created_at_ms=?7",
            rusqlite::params![
                launch_id,
                fingerprint,
                session_id,
                policy,
                worktree,
                now_ms,
                reserved_at_ms
            ],
        )
        .map_err(error)?;
    if changed != 1 {
        return Err(AgentError::Reloading("launch creation".into()));
    }
    Ok(())
}
