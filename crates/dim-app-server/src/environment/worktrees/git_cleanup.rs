use super::*;

pub(super) async fn git(
    cwd: &Path,
    args: &[&str],
    cancel: &CancellationToken,
    timeout: Duration,
) -> Result<String, WorktreeError> {
    let output = git_output(cwd, args, cancel, timeout).await?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr = stderr.trim();
        return Err(WorktreeError::Git(if stderr.is_empty() {
            format!("Git {args:?} failed with {}", output.status)
        } else {
            stderr.to_owned()
        }));
    }
    String::from_utf8(output.stdout)
        .map_err(|_| WorktreeError::Git("Git returned non-UTF-8 output".into()))
}

#[cfg(feature = "testing")]
pub(super) fn hold_creation(
    slot: &std::sync::Mutex<Option<Arc<crate::WorktreeCreationHold>>>,
) -> Arc<crate::WorktreeCreationHold> {
    let hold = Arc::new(crate::WorktreeCreationHold::default());
    *slot.lock().expect("creation hold") = Some(hold.clone());
    hold
}

#[cfg(feature = "testing")]
pub(super) async fn wait_creation_hold(
    slot: &std::sync::Mutex<Option<Arc<crate::WorktreeCreationHold>>>,
) {
    let hold = slot.lock().expect("creation hold").take();
    if let Some(hold) = hold {
        hold.reached.notify_one();
        hold.release.notified().await;
    }
}

pub(super) async fn git_unregistered(
    root: &Path,
    cancel: &CancellationToken,
) -> Result<bool, WorktreeError> {
    let output = git_output(
        root,
        &["rev-parse", "--show-toplevel"],
        cancel,
        GIT_READ_TIMEOUT,
    )
    .await?;
    if output.status.success() {
        let text = String::from_utf8_lossy(&output.stdout);
        let toplevel = std::fs::canonicalize(text.trim()).ok();
        return Ok(toplevel.as_deref() != Some(root));
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stderr = stderr.trim();
    if stderr.contains("not a git repository") || stderr.contains("not a work tree") {
        return Ok(true);
    }
    Err(WorktreeError::Git(if stderr.is_empty() {
        format!("Git rev-parse failed with {}", output.status)
    } else {
        stderr.to_owned()
    }))
}

pub(super) async fn git_status(
    cwd: &Path,
    args: &[&str],
    cancel: &CancellationToken,
) -> Result<i32, WorktreeError> {
    let output = git_output(cwd, args, cancel, GIT_READ_TIMEOUT).await?;
    Ok(output.status.code().unwrap_or(-1))
}

pub(super) async fn git_output(
    cwd: &Path,
    args: &[&str],
    cancel: &CancellationToken,
    timeout: Duration,
) -> Result<std::process::Output, WorktreeError> {
    if cancel.is_cancelled() {
        return Err(WorktreeError::Interrupted(
            "the operation was interrupted".into(),
        ));
    }
    let mut command = tokio::process::Command::new("git");
    command.arg("-C").arg(cwd).args(args).kill_on_drop(true);
    command.env("LC_ALL", "C");
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            command.env_remove(key);
        }
    }
    let output = tokio::select! {
        biased;
        _ = cancel.cancelled() => {
            return Err(WorktreeError::Interrupted("the operation was interrupted".into()));
        }
        output = tokio::time::timeout(timeout, command.output()) => output,
    };
    match output {
        Ok(Ok(output)) => Ok(output),
        Ok(Err(error)) => Err(WorktreeError::Git(format!(
            "Git could not be started: {error}"
        ))),
        Err(_) => Err(WorktreeError::Git(format!("Git {args:?} timed out"))),
    }
}

pub(super) async fn canonical(path: PathBuf) -> Result<PathBuf, WorktreeError> {
    tokio::fs::canonicalize(&path)
        .await
        .map_err(|error| WorktreeError::Store(format!("{}: {error}", path.display())))
}

pub(super) async fn path_exists(path: &Path) -> Result<bool, WorktreeError> {
    match tokio::fs::try_exists(path).await {
        Ok(exists) => Ok(exists),
        Err(error) => Err(WorktreeError::Store(format!("{}: {error}", path.display()))),
    }
}

pub(super) async fn entry_exists(path: &Path) -> Result<bool, WorktreeError> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(WorktreeError::Store(format!("{}: {error}", path.display()))),
    }
}

pub(super) async fn check_recorded_root(root: &Path, managed: &Path) -> Result<(), WorktreeError> {
    match tokio::fs::symlink_metadata(root).await {
        Ok(metadata) => {
            if !metadata.is_dir() || metadata.file_type().is_symlink() {
                return Err(WorktreeError::InUse(format!(
                    "{} is not a plain directory",
                    root.display()
                )));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(WorktreeError::Store(format!("{}: {error}", root.display())));
        }
    }
    let resolved = canonical(root.to_path_buf()).await?;
    if resolved != root || !resolved.starts_with(managed) {
        return Err(WorktreeError::InUse(format!(
            "{} resolves outside the managed root",
            root.display()
        )));
    }
    Ok(())
}

pub(super) async fn checked_subtree(
    root: &Path,
    relative: &Path,
) -> Result<PathBuf, WorktreeError> {
    let mut current = root.to_path_buf();
    for part in relative.components() {
        let Component::Normal(part) = part else {
            return Err(WorktreeError::Invalid(
                "the source workspace does not map to a relative subtree".into(),
            ));
        };
        current.push(part);
        let metadata = tokio::fs::symlink_metadata(&current)
            .await
            .map_err(|error| WorktreeError::Store(format!("{}: {error}", current.display())))?;
        if metadata.file_type().is_symlink() {
            return Err(WorktreeError::Invalid(format!(
                "{} is a symlink; the Session subtree cannot be redirected",
                current.display()
            )));
        }
    }
    let subtree = canonical(current).await?;
    let root = canonical(root.to_path_buf()).await?;
    let expected = root.join(relative);
    if subtree != expected {
        return Err(WorktreeError::Invalid(
            "the Session subtree does not resolve inside the worktree root".into(),
        ));
    }
    Ok(subtree)
}

pub(super) async fn check_unregistered_entry(entry: &Path) -> Result<(), WorktreeError> {
    match tokio::fs::symlink_metadata(entry).await {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
        Ok(_) => {
            return Err(WorktreeError::InUse(format!(
                "{} is not a plain directory under the managed root",
                entry.display()
            )));
        }
        Err(error) => return Err(WorktreeError::Store(error.to_string())),
    }
    if entry_exists(&entry.join(".git")).await? {
        return Err(WorktreeError::InUse(format!(
            "{} has a .git entry; run git worktree remove on it",
            entry.display()
        )));
    }
    Ok(())
}

pub(super) async fn check_unregistered_children(
    entry: &Path,
    root: &Path,
    force: bool,
) -> Result<Vec<PathBuf>, WorktreeError> {
    let mut empty_children = Vec::new();
    let mut children = tokio::fs::read_dir(entry)
        .await
        .map_err(|error| WorktreeError::Store(error.to_string()))?;
    while let Some(child) = children
        .next_entry()
        .await
        .map_err(|error| WorktreeError::Store(error.to_string()))?
    {
        let path = child.path();
        let metadata = tokio::fs::symlink_metadata(&path)
            .await
            .map_err(|error| WorktreeError::Store(error.to_string()))?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            if force {
                continue;
            }
            return Err(WorktreeError::InUse(format!(
                "{} is content in an unregistered directory; --force removes it",
                path.display()
            )));
        }
        let resolved = canonical(path.clone()).await?;
        if resolved != path || !resolved.starts_with(root) {
            return Err(WorktreeError::InUse(format!(
                "{} resolves outside the managed root",
                path.display()
            )));
        }
        if entry_exists(&path.join(".git")).await? {
            return Err(WorktreeError::InUse(format!(
                "{} is a Git worktree with no record; inspect it before deleting",
                path.display()
            )));
        }
        if !force {
            let mut empty = tokio::fs::read_dir(&path)
                .await
                .map_err(|error| WorktreeError::Store(error.to_string()))?;
            if empty
                .next_entry()
                .await
                .map_err(|error| WorktreeError::Store(error.to_string()))?
                .is_some()
            {
                return Err(WorktreeError::InUse(format!(
                    "{} is not empty; --force removes it",
                    path.display()
                )));
            }
            empty_children.push(path);
        }
    }
    Ok(empty_children)
}

pub(super) async fn check_unregistered_tree(entry: &Path) -> Result<(), WorktreeError> {
    let mut pending = vec![entry.to_path_buf()];
    while let Some(directory) = pending.pop() {
        if entry_exists(&directory.join(".git")).await? {
            return Err(WorktreeError::InUse(format!(
                "{} has a .git entry; run git worktree remove on it",
                directory.display()
            )));
        }
        let mut children = tokio::fs::read_dir(&directory)
            .await
            .map_err(|error| WorktreeError::Store(error.to_string()))?;
        while let Some(child) = children
            .next_entry()
            .await
            .map_err(|error| WorktreeError::Store(error.to_string()))?
        {
            let path = child.path();
            let metadata = tokio::fs::symlink_metadata(&path)
                .await
                .map_err(|error| WorktreeError::Store(error.to_string()))?;
            if metadata.is_dir() && !metadata.file_type().is_symlink() {
                pending.push(path);
            }
        }
    }
    Ok(())
}

pub(super) async fn remove_checked_entry(
    entry: &Path,
    empty_children: &[PathBuf],
    force: bool,
) -> Result<(), WorktreeError> {
    if force {
        return tokio::fs::remove_dir_all(entry)
            .await
            .map_err(|error| WorktreeError::Store(error.to_string()));
    }
    let entry = entry.to_path_buf();
    let children = empty_children.to_vec();
    tokio::task::spawn_blocking(move || remove_empty_directories(&entry, &children))
        .await
        .map_err(|error| WorktreeError::Store(format!("the removal task failed: {error}")))?
}

#[cfg(unix)]
pub(super) fn remove_empty_directories(
    entry: &Path,
    empty_children: &[PathBuf],
) -> Result<(), WorktreeError> {
    let directory = open_plain_directory(entry)?;
    for child in empty_children {
        let name = child.file_name().ok_or_else(|| {
            WorktreeError::InUse(format!("{} is not a directory entry", child.display()))
        })?;
        remove_entry(&directory, name, child)?;
    }
    let parent = entry
        .parent()
        .ok_or_else(|| WorktreeError::InUse(format!("{} has no parent", entry.display())))?;
    let parent = open_plain_directory(parent)?;
    let name = entry.file_name().ok_or_else(|| {
        WorktreeError::InUse(format!("{} is not a directory entry", entry.display()))
    })?;
    remove_entry(&parent, name, entry)
}

#[cfg(unix)]
pub(super) fn open_plain_directory(path: &Path) -> Result<std::fs::File, WorktreeError> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|error| match error.raw_os_error() {
            Some(libc::ELOOP | libc::ENOTDIR) => {
                WorktreeError::InUse(format!("{} is not a plain directory", path.display()))
            }
            _ => WorktreeError::Store(format!("{}: {error}", path.display())),
        })
}

#[cfg(unix)]
pub(super) fn remove_entry(
    directory: &std::fs::File,
    name: &OsStr,
    path: &Path,
) -> Result<(), WorktreeError> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(name.as_bytes())
        .map_err(|_| WorktreeError::InUse(format!("{} is not a directory name", path.display())))?;
    // SAFETY: `directory` is an open handle for the call and `name` is a live
    // NUL-terminated string.
    if unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR) } == 0 {
        return Ok(());
    }
    let error = std::io::Error::last_os_error();
    Err(match error.raw_os_error() {
        Some(libc::ENOTEMPTY | libc::EEXIST) => WorktreeError::InUse(format!(
            "{} is not empty; --force removes it",
            path.display()
        )),
        Some(libc::ENOTDIR | libc::ELOOP) => {
            WorktreeError::InUse(format!("{} is not a plain directory", path.display()))
        }
        _ => WorktreeError::Store(format!("{}: {error}", path.display())),
    })
}

#[cfg(not(unix))]
pub(super) fn remove_empty_directories(
    entry: &Path,
    _empty_children: &[PathBuf],
) -> Result<(), WorktreeError> {
    Err(WorktreeError::InUse(format!(
        "{} is an unregistered directory; --force removes it on this platform",
        entry.display()
    )))
}

pub(super) async fn cleanup_unregistered_root(
    repository: &Path,
    root: &Path,
    force: bool,
    cancel: &CancellationToken,
) -> Result<(), WorktreeError> {
    if cancel.is_cancelled() {
        return Err(WorktreeError::Interrupted(
            "the operation was interrupted".into(),
        ));
    }
    let resolved = tokio::fs::canonicalize(root)
        .await
        .map_err(|error| WorktreeError::Store(error.to_string()))?;
    if resolved != root {
        return Err(WorktreeError::Invalid(format!(
            "{} is redirected; refusing to remove it",
            root.display()
        )));
    }
    let mut entries = tokio::fs::read_dir(root)
        .await
        .map_err(|error| WorktreeError::Store(error.to_string()))?;
    let empty = entries
        .next_entry()
        .await
        .map_err(|error| WorktreeError::Store(error.to_string()))?
        .is_none();
    if !empty && !force {
        return Err(WorktreeError::InUse(format!(
            "{} is no longer a Git worktree and is not empty; --force removes it",
            root.display()
        )));
    }
    if cancel.is_cancelled() {
        return Err(WorktreeError::Interrupted(
            "the operation was interrupted".into(),
        ));
    }
    git(repository, &["worktree", "prune"], cancel, GIT_READ_TIMEOUT).await?;
    if !empty {
        tokio::fs::remove_dir_all(root)
            .await
            .map_err(|error| WorktreeError::Store(error.to_string()))?;
    } else {
        tokio::fs::remove_dir(root)
            .await
            .map_err(|error| WorktreeError::Store(error.to_string()))?;
    }
    Ok(())
}

pub(super) async fn existing_directory(path: &Path) -> Result<PathBuf, WorktreeError> {
    let mut path = path;
    loop {
        match tokio::fs::metadata(path).await {
            Ok(metadata) if metadata.is_dir() => return Ok(path.to_path_buf()),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(WorktreeError::Store(error.to_string())),
        }
        path = path
            .parent()
            .ok_or_else(|| WorktreeError::Invalid("the workspace does not exist".into()))?;
    }
}

pub(super) fn task_id() -> String {
    const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
    let bytes = uuid::Uuid::new_v4().into_bytes();
    let bits = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    (0..6)
        .map(|index| ALPHABET[((bits >> (5 * (5 - index))) & 0x1f) as usize] as char)
        .collect()
}

pub(super) fn overlaps(one: &Path, other: &Path) -> bool {
    one.starts_with(other) || other.starts_with(one)
}

pub(super) fn valid_task_id(task_id: &str) -> bool {
    task_id.len() == 6
        && task_id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || (b'2'..=b'7').contains(&byte))
        && Path::new(task_id)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}
