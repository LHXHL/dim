//! Bounded whole-file reads and atomic replacements for Workflow files.
//!
//! Paths are resolved by the caller. A replacement writes a sibling temporary
//! file and renames it over the destination, so a failed write leaves the
//! destination unchanged. The byte bound is the file's declared maximum; a
//! larger file is refused before it is allocated.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

static NEXT_TEMPORARY: AtomicU64 = AtomicU64::new(0);
static MANAGEMENT: Mutex<()> = Mutex::new(());

/// Takes the lock that makes a management check and the write it guards one
/// step.
///
/// Management runs in one process, so this lock is the whole of the exclusion:
/// two callers that check for a name and then write cannot both pass the check.
pub(crate) fn management_lock() -> MutexGuard<'static, ()> {
    MANAGEMENT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Debug)]
pub(crate) enum ReadError {
    TooLarge { limit: usize },
    NotUtf8,
    Io(io::Error),
}

/// Reads one UTF-8 file, at most `limit` bytes, or `None` when it is missing.
pub(crate) fn read_bounded(path: &Path, limit: usize) -> Result<Option<String>, ReadError> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(ReadError::Io(error)),
    };
    if file.metadata().map_err(ReadError::Io)?.len() > limit as u64 {
        return Err(ReadError::TooLarge { limit });
    }
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(ReadError::Io)?;
    if bytes.len() > limit {
        return Err(ReadError::TooLarge { limit });
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| ReadError::NotUtf8)
}

/// Replaces `path` with `bytes`, creating its parent directory when missing.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "a Workflow file path has a parent",
        )
    })?;
    fs::create_dir_all(parent)?;
    let name = path
        .file_name()
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "a Workflow file path has a file name",
            )
        })?
        .to_string_lossy()
        .into_owned();
    let temporary = parent.join(format!(
        ".{name}.tmp-{}-{}",
        std::process::id(),
        NEXT_TEMPORARY.fetch_add(1, Ordering::Relaxed)
    ));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let result = (|| {
        let mut file = options.open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        replace(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(unix)]
fn replace(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)
}

#[cfg(not(unix))]
fn replace(from: &Path, to: &Path) -> io::Result<()> {
    match fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(_) if to.exists() => {
            fs::remove_file(to)?;
            fs::rename(from, to)
        }
        Err(error) => Err(error),
    }
}
