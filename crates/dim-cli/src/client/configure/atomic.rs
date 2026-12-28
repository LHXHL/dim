#[cfg(unix)]
use std::fs::File;
use std::fs::OpenOptions;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

pub(crate) fn update(
    path: &Path,
    mode: Option<u32>,
    update: impl FnOnce(Option<&[u8]>) -> io::Result<Option<Vec<u8>>>,
) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(sibling(path, ".lock"))?;
    lock.lock().map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("cannot lock {}: {error}", path.display()),
        )
    })?;
    let file = resolve(path)?;
    let current = match std::fs::read(&file) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let Some(bytes) = update(current.as_deref())? else {
        return Ok(());
    };
    let temp = sibling(&file, &format!(".{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&temp);
    if let Err(error) =
        write_temp(&temp, &file, mode, &bytes).and_then(|()| std::fs::rename(&temp, &file))
    {
        let _ = std::fs::remove_file(&temp);
        return Err(error);
    }
    sync_dir(&file).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!(
                "{} was replaced but its directory could not be synced: {error}",
                file.display()
            ),
        )
    })
}

fn resolve(path: &Path) -> io::Result<PathBuf> {
    match std::fs::canonicalize(path) {
        Ok(file) => Ok(file),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(path.to_owned()),
        Err(error) => Err(error),
    }
}

fn write_temp(temp: &Path, path: &Path, mode: Option<u32>, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(temp)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = mode.or_else(|| {
            std::fs::metadata(path)
                .ok()
                .map(|meta| meta.permissions().mode() & 0o777)
        });
        if let Some(mode) = mode {
            file.set_permissions(std::fs::Permissions::from_mode(mode))?;
        }
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
    file.write_all(bytes)?;
    file.sync_all()
}

fn sync_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        let dir = path.parent().unwrap_or_else(|| Path::new("."));
        File::open(dir)?.sync_all()?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

#[cfg(test)]
pub(crate) struct TestChildren(pub(crate) Vec<std::process::Child>);

#[cfg(test)]
impl TestChildren {
    pub(crate) fn wait(&mut self) {
        use std::time::{Duration, Instant};
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let mut running = false;
            for child in &mut self.0 {
                match child.try_wait().expect("poll the lock-flow child") {
                    Some(status) => assert!(status.success(), "child {}: {status}", child.id()),
                    None => running = true,
                }
            }
            if !running {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "lock-flow children did not exit within 60 seconds"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[cfg(test)]
impl Drop for TestChildren {
    fn drop(&mut self) {
        for child in &mut self.0 {
            let _ = child.kill();
        }
        for child in &mut self.0 {
            let _ = child.wait();
        }
    }
}

#[cfg(test)]
pub(crate) fn test_in_child() -> bool {
    const CHILD: &str = "DIM_TEST_ATOMIC_FLOW";
    let thread = std::thread::current();
    let test = thread.name().expect("the test thread has its test's name");
    if std::env::var(CHILD).as_deref() == Ok(test) {
        return false;
    }
    let mut children = TestChildren(vec![
        std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test])
            .env(CHILD, test)
            .spawn()
            .expect("start the lock-flow child"),
    ]);
    children.wait();
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_write_waits_for_a_held_lock_and_then_writes() {
        if test_in_child() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, b"{}\n").unwrap();
        let held = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(sibling(&path, ".lock"))
            .unwrap();
        held.lock().unwrap();
        let (wrote, written) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let waiter = path.clone();
            scope.spawn(move || {
                update(&waiter, None, |current| {
                    Ok(Some(current.unwrap_or_default().to_vec()))
                })
                .unwrap();
                wrote.send(()).unwrap();
            });
            assert!(
                written.recv_timeout(Duration::from_millis(100)).is_err(),
                "a writer must wait for a lock another one holds"
            );
            drop(held);
        });
        written
            .recv_timeout(Duration::from_secs(60))
            .expect("the writer must write once the lock is released");
        assert_eq!(std::fs::read(&path).unwrap(), b"{}\n");
    }
}
