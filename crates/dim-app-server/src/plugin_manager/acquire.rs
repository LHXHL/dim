use super::PluginError;
use super::record::Manifest;
use std::path::{Path, PathBuf};
use tokio::process::Command;

pub fn check_id(id: &str) -> Result<(), PluginError> {
    let valid = (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        && id != "builtin"
        && id != "default";
    if valid {
        Ok(())
    } else {
        Err(PluginError::new(
            "invalid_id",
            format!("{id:?} must match [a-z0-9_-]{{1,64}} and not be builtin or default"),
        ))
    }
}

#[derive(Clone, Debug)]
pub struct PluginsDir {
    root: PathBuf,
}

impl PluginsDir {
    pub fn new(home: &Path) -> Self {
        Self {
            root: home.join("plugins"),
        }
    }

    fn staging_root(&self) -> PathBuf {
        self.root.join(".staging")
    }

    fn id_dir(&self, id: &str) -> Result<PathBuf, PluginError> {
        check_id(id)?;
        Ok(self.root.join(id))
    }

    fn key_dir(&self, id: &str, key: &str) -> Result<PathBuf, PluginError> {
        if !key_name(key) {
            return Err(outside(key));
        }
        Ok(self.id_dir(id)?.join(key))
    }

    pub fn acquisition_dir(&self, id: &str, key: &str) -> Result<PathBuf, PluginError> {
        let id_dir = self
            .key_dir(id, key)?
            .parent()
            .expect("a key directory has a parent")
            .to_owned();
        for _ in 0..8 {
            let suffix = uuid::Uuid::new_v4().simple().to_string();
            let dir = id_dir.join(format!("{key}+{}", &suffix[..16]));
            self.check(&dir)?;
            if !dir.exists() {
                return Ok(dir);
            }
        }
        Err(acquire_failed("no free acquisition directory"))
    }

    pub fn check(&self, dir: &Path) -> Result<(), PluginError> {
        let relative = dir.strip_prefix(&self.root).map_err(|_| outside(dir))?;
        let parts: Vec<_> = relative
            .components()
            .map(|component| match component {
                std::path::Component::Normal(part) => part.to_str().ok_or_else(|| outside(dir)),
                _ => Err(outside(dir)),
            })
            .collect::<Result<_, _>>()?;
        let shaped = match parts.as_slice() {
            [".staging", random] => !random.is_empty(),
            [".python"] => true,
            [id] => check_id(id).is_ok(),
            [id, name] => self.key_dir(id, name).is_ok() || acquisition(name),
            _ => false,
        };
        if !shaped {
            return Err(outside(dir));
        }
        self.real_dirs(dir)
    }

    fn real_dirs(&self, dir: &Path) -> Result<(), PluginError> {
        let relative = dir.strip_prefix(&self.root).map_err(|_| outside(dir))?;
        let mut path = self.root.clone();
        for part in std::iter::once(None).chain(relative.components().map(Some)) {
            if let Some(part) = part {
                path.push(part);
            }
            match std::fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
                Ok(_) => return Err(outside(&path)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(error) => return Err(acquire_failed(error)),
            }
        }
        Ok(())
    }

    fn create(&self, dir: &Path) -> Result<(), PluginError> {
        self.check(dir)?;
        let relative = dir.strip_prefix(&self.root).map_err(|_| outside(dir))?;
        let mut path = self.root.clone();
        for part in std::iter::once(None).chain(relative.components().map(Some)) {
            if let Some(part) = part {
                path.push(part);
            }
            match std::fs::create_dir(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    match std::fs::symlink_metadata(&path) {
                        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
                        _ => return Err(outside(&path)),
                    }
                }
                Err(error) => return Err(acquire_failed(error)),
            }
        }
        Ok(())
    }

    pub fn python_link(&self, package: &str, target: &Path) -> Result<(), PluginError> {
        let python = self.python_dir(package)?;
        let link = python.join(package);
        self.create(&python)?;
        match std::fs::symlink_metadata(&link) {
            Ok(meta) if meta.file_type().is_symlink() => {
                if std::fs::read_link(&link).is_ok_and(|current| current == target) {
                    return Ok(());
                }
                remove_link(&link).map_err(acquire_failed)?;
            }
            Ok(_) => return Err(outside(&link)),
            Err(_) => {}
        }
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(target, &link);
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_dir(target, &link);
        made.map_err(acquire_failed)
    }

    pub fn remove_python_link(&self, package: &str) {
        let Ok(python) = self.python_dir(package) else {
            return;
        };
        let link = python.join(package);
        if std::fs::symlink_metadata(&link).is_ok_and(|meta| meta.file_type().is_symlink()) {
            let _ = remove_link(&link);
        }
    }

    fn python_dir(&self, package: &str) -> Result<PathBuf, PluginError> {
        if !python_package(package) {
            return Err(outside(package));
        }
        let python = self.root.join(".python");
        self.check(&python)?;
        Ok(python)
    }

    pub fn stage(&self) -> Result<Staging, PluginError> {
        let dir = self
            .staging_root()
            .join(uuid::Uuid::new_v4().simple().to_string());
        self.create(&dir)?;
        Ok(Staging(Some(dir)))
    }

    pub fn delete(&self, dir: &Path) -> Result<(), PluginError> {
        self.check(dir)?;
        match std::fs::remove_dir_all(dir) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                Err(acquire_failed(error))
            }
            _ => Ok(()),
        }
    }

    pub fn clean(&self, installed: &[PathBuf]) {
        if self.real_dirs(&self.staging_root()).is_err() {
            return;
        }
        let _ = std::fs::remove_dir_all(self.staging_root());
        let Ok(ids) = std::fs::read_dir(&self.root) else {
            return;
        };
        for id in ids.flatten() {
            let id_dir = id.path();
            if id.file_name().to_string_lossy().starts_with('.') || self.check(&id_dir).is_err() {
                continue;
            }
            let local = installed.iter().any(|dir| {
                dir.starts_with(&id_dir) && dir.parent() != Some(id_dir.as_path()) || dir == &id_dir
            });
            if local {
                continue;
            }
            if let Ok(commits) = std::fs::read_dir(&id_dir) {
                for commit in commits.flatten() {
                    let dir = commit.path();
                    if !installed.contains(&dir) && self.check(&dir).is_ok() {
                        let _ = self.delete(&dir);
                    }
                }
            }
            let _ = std::fs::remove_dir(&id_dir);
        }
    }
}

pub struct Staging(Option<PathBuf>);

impl Staging {
    pub fn in_root(root: &Path) -> Result<Self, PluginError> {
        std::fs::create_dir_all(root).map_err(acquire_failed)?;
        let dir = root.join(uuid::Uuid::new_v4().simple().to_string());
        std::fs::create_dir(&dir).map_err(acquire_failed)?;
        Ok(Staging(Some(dir)))
    }

    pub fn path(&self) -> &Path {
        self.0.as_deref().expect("staging directory")
    }

    pub fn place(self, dirs: &PluginsDir, target: &Path) -> Result<PathBuf, PluginError> {
        dirs.check(target)?;
        let parent = target.parent().expect("a clone directory has a parent");
        dirs.create(parent)?;
        std::fs::rename(work_dir(&self), target).map_err(acquire_failed)?;
        Ok(target.to_owned())
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if let Some(dir) = self.0.take() {
            let _ = std::fs::remove_dir_all(&dir);
            if let Some(parent) = dir.parent() {
                let _ = std::fs::remove_dir(parent);
            }
        }
    }
}

fn acquisition(name: &str) -> bool {
    let Some((key, suffix)) = name.split_once('+') else {
        return false;
    };
    let hex = |byte: u8| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte);
    key_name(key) && suffix.len() == 16 && suffix.bytes().all(hex)
}

fn key_name(key: &str) -> bool {
    let commit = key.len() >= 7 && key.bytes().all(|byte| byte.is_ascii_hexdigit());
    commit || super::record::is_version(key)
}

pub fn python_package(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn remove_link(link: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        std::fs::remove_dir(link)
    }
    #[cfg(not(windows))]
    {
        std::fs::remove_file(link)
    }
}

fn outside(dir: impl std::fmt::Debug) -> PluginError {
    PluginError::new(
        "path_outside_plugins",
        format!("{dir:?} is not a PluginManager directory"),
    )
}

fn acquire_failed(error: impl std::fmt::Display) -> PluginError {
    PluginError::new("acquire_failed", error.to_string())
}

pub fn git_url_safe(git: &str) -> String {
    match url::Url::parse(git) {
        Ok(mut url) if matches!(url.scheme(), "https" | "ssh") && url.host_str().is_some() => {
            let _ = url.set_username("");
            let _ = url.set_password(None);
            url.set_query(None);
            url.set_fragment(None);
            url.to_string()
        }
        _ => "Git repository".into(),
    }
}

pub fn check_git_url(url: &str) -> Result<(), PluginError> {
    let refused = || {
        PluginError::new(
            "invalid_source",
            "Use an https:// or ssh:// Git URL without whitespace",
        )
    };
    let (scheme, rest) = url.split_once("://").ok_or_else(refused)?;
    if !matches!(scheme, "https" | "ssh")
        || rest.is_empty()
        || url.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(refused());
    }
    Ok(())
}

pub fn check_ref(reference: &str) -> Result<(), PluginError> {
    if reference.is_empty()
        || reference.starts_with('-')
        || reference
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(PluginError::new(
            "invalid_source",
            format!("{reference:?} is not a Git ref"),
        ));
    }
    Ok(())
}

fn git(hooks: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .arg("-c")
        .arg(format!("core.hooksPath={}", hooks.display()))
        .args([
            "-c",
            "protocol.file.allow=never",
            "-c",
            "protocol.ext.allow=never",
        ])
        .args(["-c", "submodule.recurse=false", "-c", "core.symlinks=true"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    command
}

async fn run(mut command: Command) -> Result<String, PluginError> {
    let output = command.output().await.map_err(acquire_failed)?;
    if !output.status.success() {
        return Err(acquire_failed(
            String::from_utf8_lossy(&output.stderr).trim(),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

pub async fn clone(
    url: &str,
    reference: Option<&str>,
    staging: &Staging,
) -> Result<String, PluginError> {
    check_git_url(url)?;
    if let Some(reference) = reference {
        check_ref(reference)?;
    }
    let dir = staging.path();
    let hooks = dir.join("hooks");
    let work = dir.join("work");
    std::fs::create_dir(&hooks).map_err(acquire_failed)?;
    let mut command = git(&hooks);
    command.args(["clone", "--no-recurse-submodules", "--quiet"]);
    if let Some(reference) = reference {
        command.arg("--branch").arg(reference);
    }
    command.arg("--").arg(url).arg(&work);
    run(command).await?;
    let mut command = git(&hooks);
    command.current_dir(&work).args(["rev-parse", "HEAD"]);
    let commit = run(command).await?;
    let work = std::fs::canonicalize(&work).map_err(acquire_failed)?;
    check_links(&work, &work)?;
    Ok(commit)
}

pub fn work_dir(staging: &Staging) -> PathBuf {
    staging.path().join("work")
}

pub fn check_links(root: &Path, dir: &Path) -> Result<(), PluginError> {
    for entry in std::fs::read_dir(dir).map_err(acquire_failed)? {
        let entry = entry.map_err(acquire_failed)?;
        let path = entry.path();
        let kind = entry.file_type().map_err(acquire_failed)?;
        if kind.is_symlink() {
            let leads_inside = std::fs::canonicalize(&path)
                .map(|target| target.starts_with(root))
                .unwrap_or(false);
            if !leads_inside {
                return Err(PluginError::new(
                    "invalid_manifest",
                    format!(
                        "{}: a symbolic link leads outside the plugin",
                        path.trim_prefix(root).display()
                    ),
                ));
            }
        } else if kind.is_dir() {
            check_links(root, &path)?;
        }
    }
    Ok(())
}

pub fn manifest_of(staging: &Staging) -> Result<Manifest, PluginError> {
    let work = std::fs::canonicalize(work_dir(staging)).map_err(acquire_failed)?;
    Manifest::read(&work)
}

pub fn copy(from: &Path, to: &Path) -> Result<(), PluginError> {
    let source = std::fs::canonicalize(from)
        .map_err(|error| acquire_failed(format!("{}: {error}", from.display())))?;
    if !source.is_dir() {
        return Err(acquire_failed(format!(
            "{}: not a directory",
            from.display()
        )));
    }
    check_links(&source, &source)?;
    copy_tree(&source, to)
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), PluginError> {
    std::fs::create_dir(to).map_err(acquire_failed)?;
    for entry in std::fs::read_dir(from).map_err(acquire_failed)? {
        let entry = entry.map_err(acquire_failed)?;
        let kind = entry.file_type().map_err(acquire_failed)?;
        if kind.is_dir() && entry.file_name() == "node_modules" {
            continue;
        }
        let path = entry.path();
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copy_tree(&path, &target)?;
        } else if kind.is_symlink() {
            copy_link(&path, &target)?;
        } else {
            std::fs::copy(&path, &target).map_err(acquire_failed)?;
        }
    }
    Ok(())
}

fn copy_link(from: &Path, to: &Path) -> Result<(), PluginError> {
    let target = std::fs::read_link(from).map_err(acquire_failed)?;
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(target, to);
    #[cfg(windows)]
    let made = if std::fs::metadata(from).is_ok_and(|meta| meta.is_dir()) {
        std::os::windows::fs::symlink_dir(target, to)
    } else {
        std::os::windows::fs::symlink_file(target, to)
    };
    made.map_err(acquire_failed)
}
