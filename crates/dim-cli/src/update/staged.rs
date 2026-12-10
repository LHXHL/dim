use super::{Install, run_manager};
use dim_agent_capabilities::host_platform::ProcessTree;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;

const STAGING: &str = ".dimcode-staging";

const INTERRUPTED: &str = "Update interrupted while checking the installed commands";

enum Outcome {
    Switched(Vec<String>),
    Failed(String),
    Stranded(String),
}

pub(super) async fn update(
    install: &Install,
    cancel: &CancellationToken,
) -> Result<Vec<String>, String> {
    if install.recovery.is_some() {
        let live = manifest_version(&package_at(&install.directory, &install.package))?;
        if live != dim_agent_capabilities::build::VERSION {
            return Err(
                "The installed version changed during startup. Run the command again.".to_owned(),
            );
        }
    }
    let kept = install.directory.join(STAGING);
    let root = kept.join(&install.package);
    clear(install, &root)?;
    let staging = root.join(format!("staging-{}", std::process::id()));
    std::fs::create_dir_all(&staging)
        .map_err(|error| format!("Cannot create {}: {error}", staging.display()))?;
    match replace(install, &staging, cancel).await {
        Outcome::Switched(warnings) => {
            finished(&root, &kept);
            Ok(warnings)
        }
        Outcome::Failed(error) => {
            finished(&root, &kept);
            Err(error)
        }
        Outcome::Stranded(error) => Err(error),
    }
}

fn finished(root: &Path, kept: &Path) {
    let _ = std::fs::remove_dir_all(root);
    let _ = std::fs::remove_dir(kept);
}

fn clear(install: &Install, root: &Path) -> Result<(), String> {
    if !root.exists() {
        return Ok(());
    }
    let live = package_at(&install.directory, &install.package);
    if !live.is_dir()
        && let Some(previous) = retired(root)
    {
        return Err(format!(
            "An earlier update left {} at {} and the installation has no package, so {} was kept. Restore it with:\n  mv {} {}",
            install.package,
            previous.display(),
            root.display(),
            previous.display(),
            live.display()
        ));
    }
    std::fs::remove_dir_all(root)
        .map_err(|error| format!("Cannot clear {}: {error}", root.display()))
}

fn retired(root: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(root).ok()?;
    entries.flatten().find_map(|entry| {
        let retired = entry.path().join("retired");
        retired.is_dir().then_some(retired)
    })
}

fn package_at(prefix: &Path, package: &str) -> PathBuf {
    prefix.join("lib").join("node_modules").join(package)
}

async fn replace(install: &Install, staging: &Path, cancel: &CancellationToken) -> Outcome {
    if let Err(error) = run_manager(install, install.staging_command(staging), cancel.clone()).await
    {
        return Outcome::Failed(error);
    }
    let live = package_at(&install.directory, &install.package);
    let staged = package_at(staging, &install.package);
    let version = match staged_version(install, &staged) {
        Ok(version) => version,
        Err(error) => return Outcome::Failed(error),
    };
    let new = match staged_commands(staging, &staged) {
        Ok(new) => new,
        Err(error) => return Outcome::Failed(error),
    };
    if let Err(error) = verify_recovery(install, &staged, &version, &new) {
        return Outcome::Failed(error);
    }
    if let Err(error) = check_ownership(install, &new) {
        return Outcome::Failed(error);
    }
    let (retire, warnings) = match declared_commands(&live) {
        Ok(previous) => (
            live_commands(&install.directory, &install.package)
                .into_iter()
                .filter(|command| previous.iter().any(|declared| declared == command))
                .collect::<Vec<_>>(),
            Vec::new(),
        ),
        Err(error) => (Vec::new(), vec![format!("{error}; no command was retired")]),
    };
    let switch = match switch_in(&live, &staged, staging.join("retired")) {
        Ok(switch) => switch,
        Err(outcome) => return outcome,
    };
    let mut changes = Vec::new();
    let checked = match link_bins(
        &install.directory,
        &install.package,
        &retire,
        &new,
        staging,
        &mut changes,
    ) {
        Ok(()) => verify_entries(&install.directory, &new, &version, cancel).await,
        Err(error) => Err(error),
    };
    if let Err(error) = checked {
        let undone = undo(&changes, staging);
        return match switch.revert() {
            Ok(settled) => Outcome::Failed(format!("{error}{}; {settled}", notes(undone))),
            Err(revert) => Outcome::Stranded(format!("{error}{}; {revert}", notes(undone))),
        };
    }
    Outcome::Switched(warnings)
}

struct Command {
    name: String,
    file: String,
}

fn staged_version(install: &Install, staged: &Path) -> Result<String, String> {
    let version = manifest_version(staged).map_err(incomplete)?;
    let current = dim_agent_capabilities::build::VERSION;
    let channel = super::channel(current);
    if super::channel(&version) != channel || !super::newer(current, &version) {
        return Err(format!(
            "The package manager installed {version}, which is not a newer {channel} version than {current}; the installation is unchanged"
        ));
    }
    if !platform_package(&install.package, staged) {
        return Err(incomplete(format!(
            "no platform package beside it in {}",
            staged.join("node_modules").display()
        )));
    }
    Ok(version)
}

fn incomplete(error: String) -> String {
    format!("The package manager reported success but the staged package is incomplete: {error}")
}

fn verify_recovery(
    install: &Install,
    staged: &Path,
    version: &str,
    new: &[Command],
) -> Result<(), String> {
    let Some(recovery) = &install.recovery else {
        return Ok(());
    };
    if recovery.skipped.as_deref() == Some(version) {
        return Err(format!(
            "{version} is marked as skipped; the installation is unchanged"
        ));
    }
    let launcher = super::entry_point(&install.package);
    if !new.iter().any(|command| command.name == launcher) {
        return Err(incomplete(format!("missing the {launcher} command")));
    }
    verify_store_format(staged, version, recovery.store_format)
}

fn manifest_version(package: &Path) -> Result<String, String> {
    let path = package.join("package.json");
    let text = std::fs::read_to_string(&path)
        .map_err(|error| format!("Cannot read {}: {error}", path.display()))?;
    let value: serde_json::Value = serde_json::from_str(&text)
        .map_err(|error| format!("Cannot parse {}: {error}", path.display()))?;
    value
        .get("version")
        .and_then(|version| version.as_str())
        .map(str::to_owned)
        .ok_or_else(|| format!("{} has no version", path.display()))
}

fn staged_commands(staging: &Path, staged: &Path) -> Result<Vec<Command>, String> {
    let bin = staging.join("bin");
    let entries = match std::fs::read_dir(&bin) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Err(no_command(&bin)),
        Err(error) => return Err(format!("Cannot read {}: {error}", bin.display())),
    };
    let mut commands = Vec::new();
    for entry in entries {
        let path = entry
            .map_err(|error| format!("Cannot read {}: {error}", bin.display()))?
            .path();
        let name = single(&path)
            .ok_or_else(|| incomplete(format!("{} does not name one command", path.display())))?;
        let target = std::fs::read_link(&path)
            .map_err(|error| format!("{} is not a link ({error})", path.display()))?;
        let resolved = resolve(&path, &target);
        let file = resolved.strip_prefix(staged).map_err(|_| {
            incomplete(format!(
                "{} points at {}, which is outside the staged package",
                path.display(),
                resolved.display()
            ))
        })?;
        if !resolved.is_file() {
            return Err(incomplete(format!(
                "{} points at {}, which is not a file",
                path.display(),
                resolved.display()
            )));
        }
        commands.push(Command {
            name: name.to_owned(),
            file: file.to_string_lossy().into_owned(),
        });
    }
    if commands.is_empty() {
        return Err(no_command(&bin));
    }
    Ok(commands)
}

fn no_command(bin: &Path) -> String {
    incomplete(format!(
        "the manager linked no command in {}",
        bin.display()
    ))
}

fn single(path: &Path) -> Option<&str> {
    let name = path.file_name()?.to_str()?;
    let mut components = Path::new(name).components();
    (matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none())
        .then_some(name)
}

fn resolve(link: &Path, target: &Path) -> PathBuf {
    let mut resolved = if target.is_absolute() {
        PathBuf::from("/")
    } else {
        link.parent().unwrap_or(Path::new("")).to_path_buf()
    };
    for component in target.components() {
        match component {
            Component::Normal(part) => resolved.push(part),
            Component::ParentDir => {
                resolved.pop();
            }
            _ => {}
        }
    }
    resolved
}

fn declared_commands(package: &Path) -> Result<Vec<String>, String> {
    let path = package.join("package.json");
    let text = std::fs::read_to_string(&path)
        .map_err(|error| format!("Cannot read {}: {error}", path.display()))?;
    let value: serde_json::Value = serde_json::from_str(&text)
        .map_err(|error| format!("Cannot parse {}: {error}", path.display()))?;
    let name = value.get("name").and_then(|name| name.as_str());
    Ok(normalized_commands(&value, name))
}

fn normalized_commands(manifest: &serde_json::Value, name: Option<&str>) -> Vec<String> {
    let mut declared: Vec<(String, String)> = Vec::new();
    match manifest.get("bin") {
        Some(serde_json::Value::String(file)) => {
            if let Some(name) = name {
                declared.push((name.to_owned(), file.clone()));
            }
        }
        Some(serde_json::Value::Array(entries)) => {
            for entry in entries.iter().filter_map(|entry| entry.as_str()) {
                declared.push((basename(entry, '/'), entry.to_owned()));
            }
        }
        Some(serde_json::Value::Object(map)) => {
            for (key, file) in map {
                let Some(file) = file.as_str() else {
                    continue;
                };
                declared.push((key.clone(), file.to_owned()));
            }
        }
        _ => {}
    }
    declared
        .into_iter()
        .filter_map(|(key, file)| {
            let key = basename(&key.replace(['\\', ':'], "/"), '/');
            let target = resolve_from_root(&file.replace('\\', "/"));
            (!matches!(key.as_str(), "" | "." | "..") && !target.is_empty()).then_some(key)
        })
        .collect()
}

fn basename(path: &str, separator: char) -> String {
    let path = path.trim_end_matches(separator);
    path.rsplit(separator).next().unwrap_or_default().to_owned()
}

fn resolve_from_root(path: &str) -> String {
    let mut resolved: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                resolved.pop();
            }
            segment => resolved.push(segment),
        }
    }
    resolved.join("/")
}

fn live_commands(prefix: &Path, package: &str) -> Vec<String> {
    let live = package_at(prefix, package);
    let Ok(entries) = std::fs::read_dir(prefix.join("bin")) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let target = std::fs::read_link(&path).ok()?;
            resolve(&path, &target).starts_with(&live).then_some(())?;
            single(&path).map(str::to_owned)
        })
        .collect()
}

fn verify_store_format(staged: &Path, version: &str, format: u32) -> Result<(), String> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct ReleaseManifest {
        schema_version: u32,
        version: String,
        platform: String,
        store_formats: Vec<u32>,
    }

    let platform = match std::env::consts::OS {
        "macos" => "darwin",
        os => os,
    };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        arch => arch,
    };
    let platform = format!("{platform}-{arch}");
    let payload = staged
        .join("node_modules")
        .join(format!("dimcode-{platform}"));
    let declaration = std::fs::read(payload.join("release-manifest.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<ReleaseManifest>(&bytes).ok())
        .filter(|manifest| {
            manifest.schema_version == 1
                && manifest.version == version
                && manifest.platform == platform
                && payload.join("bin/dimcode").is_file()
        });
    let Some(declaration) = declaration else {
        return Err(format!(
            "{version} does not declare support for native store v{format}."
        ));
    };
    if !declaration.store_formats.contains(&format) {
        return Err(format!(
            "{version} does not support native store v{format}."
        ));
    }
    Ok(())
}

fn platform_package(package: &str, staged: &Path) -> bool {
    let family = package
        .rsplit_once('-')
        .map_or(package, |(family, _)| family);
    let Ok(entries) = std::fs::read_dir(staged.join("node_modules")) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        name.starts_with(family)
            && name != package
            && !name.ends_with("-web")
            && entry.path().is_dir()
    })
}

fn check_ownership(install: &Install, new: &[Command]) -> Result<(), String> {
    let live = package_at(&install.directory, &install.package);
    let bin = install.directory.join("bin");
    for command in new {
        let path = bin.join(&command.name);
        let current = match std::fs::read_link(&path) {
            Ok(current) => current,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(format!(
                    "{} is not a link ({error}); remove it and retry",
                    path.display()
                ));
            }
        };
        let resolved = resolve(&path, &current);
        if !resolved.starts_with(&live) {
            return Err(format!(
                "Cannot install {}: {} belongs to another package and points at {}, so taking the command would remove it. Remove the link and retry; the installation is unchanged",
                command.name,
                path.display(),
                resolved.display()
            ));
        }
    }
    Ok(())
}

enum Switch {
    Placed {
        live: PathBuf,
    },
    Exchanged {
        live: PathBuf,
        staged: PathBuf,
    },
    Renamed {
        live: PathBuf,
        staged: PathBuf,
        retired: PathBuf,
    },
}

fn switch_in(live: &Path, staged: &Path, retired: PathBuf) -> Result<Switch, Outcome> {
    if !live.exists() {
        return match std::fs::rename(staged, live) {
            Ok(()) => Ok(Switch::Placed {
                live: live.to_path_buf(),
            }),
            Err(error) => Err(Outcome::Failed(format!(
                "Cannot place {}: {error}",
                staged.display()
            ))),
        };
    }
    match exchange(live, staged) {
        Ok(()) => {
            return Ok(Switch::Exchanged {
                live: live.to_path_buf(),
                staged: staged.to_path_buf(),
            });
        }
        Err(error) if refused(&error) => {}
        Err(error) => {
            return Err(Outcome::Failed(format!(
                "Cannot replace {}: {error}",
                live.display()
            )));
        }
    }
    if let Err(error) = std::fs::rename(live, &retired) {
        return Err(Outcome::Failed(format!(
            "Cannot move {} aside: {error}",
            live.display()
        )));
    }
    if let Err(error) = std::fs::rename(staged, live) {
        return Err(match std::fs::rename(&retired, live) {
            Ok(()) => Outcome::Failed(format!("Cannot place {}: {error}", staged.display())),
            Err(restore) => Outcome::Stranded(format!(
                "Cannot place the staged package ({error}) and cannot move the previous one back ({restore}); the previous version is {} and belongs at {}",
                retired.display(),
                live.display()
            )),
        });
    }
    Ok(Switch::Renamed {
        live: live.to_path_buf(),
        staged: staged.to_path_buf(),
        retired,
    })
}

impl Switch {
    fn revert(self) -> Result<String, String> {
        match self {
            Switch::Placed { live } => std::fs::remove_dir_all(&live)
                .map(|()| "the staged package was removed".to_owned())
                .map_err(|error| format!("cannot remove {} ({error})", live.display())),
            Switch::Exchanged { live, staged } => exchange(&live, &staged)
                .map(|()| "the previous version is back".to_owned())
                .map_err(|error| {
                    format!(
                        "cannot exchange back ({error}); the previous version is {}",
                        staged.display()
                    )
                }),
            Switch::Renamed {
                live,
                staged,
                retired,
            } => std::fs::rename(&live, &staged)
                .and_then(|()| std::fs::rename(&retired, &live))
                .map(|()| "the previous version is back".to_owned())
                .map_err(|error| {
                    format!(
                        "cannot put the previous version back ({error}); the previous one is {}",
                        retired.display()
                    )
                }),
        }
    }
}

fn refused(error: &std::io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(code) if code == libc::ENOTSUP || code == libc::EINVAL || code == libc::ENOSYS
    )
}

#[cfg(target_os = "macos")]
fn exchange(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let from = CString::new(from.as_os_str().as_bytes())?;
    let to = CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: both arguments are NUL-terminated paths that outlive the call,
    // and RENAME_SWAP is the flag renamex_np defines.
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_SWAP) } == 0 {
        return Ok(());
    }
    Err(std::io::Error::last_os_error())
}

#[cfg(target_os = "linux")]
fn exchange(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let from = CString::new(from.as_os_str().as_bytes())?;
    let to = CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: the call takes two NUL-terminated paths that outlive it, the
    // AT_FDCWD both sides are relative to, and RENAME_EXCHANGE; it moves
    // nothing and sets errno when it fails.
    let status = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_EXCHANGE as libc::c_uint,
        )
    };
    if status == 0 {
        return Ok(());
    }
    Err(std::io::Error::last_os_error())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn exchange(_from: &Path, _to: &Path) -> std::io::Result<()> {
    Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
}

enum BinChange {
    Added(PathBuf),
    Replaced(PathBuf, PathBuf),
}

fn link_bins(
    prefix: &Path,
    package: &str,
    previous: &[String],
    new: &[Command],
    staging: &Path,
    changes: &mut Vec<BinChange>,
) -> Result<(), String> {
    let root = prefix.join("bin");
    let live = package_at(prefix, package);
    std::fs::create_dir_all(&root)
        .map_err(|error| format!("Cannot create {}: {error}", root.display()))?;
    for command in new {
        let target = format!("../lib/node_modules/{package}/{}", command.file);
        let path = root.join(&command.name);
        match std::fs::read_link(&path) {
            Ok(current) if current == Path::new(&target) => {}
            Ok(current) => {
                place_link(&path, &target, staging)?;
                changes.push(BinChange::Replaced(path, current));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                place_link(&path, &target, staging)?;
                changes.push(BinChange::Added(path));
            }
            Err(error) => return Err(format!("Cannot read {}: {error}", path.display())),
        }
    }
    for command in previous {
        if new.iter().any(|installed| &installed.name == command) {
            continue;
        }
        let path = root.join(command);
        let Ok(target) = std::fs::read_link(&path) else {
            continue;
        };
        if !resolve(&path, &target).starts_with(&live) {
            continue;
        }
        std::fs::remove_file(&path)
            .map_err(|error| format!("Cannot remove {}: {error}", path.display()))?;
        changes.push(BinChange::Replaced(path, target));
    }
    Ok(())
}

fn place_link(path: &Path, target: &str, staging: &Path) -> Result<(), String> {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temp = staging.join(format!("{name}.link"));
    let _ = std::fs::remove_file(&temp);
    std::os::unix::fs::symlink(target, &temp)
        .map_err(|error| format!("Cannot create {}: {error}", temp.display()))?;
    std::fs::rename(&temp, path).map_err(|error| {
        let _ = std::fs::remove_file(&temp);
        format!("Cannot place {}: {error}", path.display())
    })
}

fn undo(changes: &[BinChange], staging: &Path) -> Vec<String> {
    let mut notes = Vec::new();
    for change in changes.iter().rev() {
        let result = match change {
            BinChange::Added(path) => std::fs::remove_file(path)
                .map_err(|error| format!("cannot remove {} ({error})", path.display())),
            BinChange::Replaced(path, target) => {
                place_link(path, &target.to_string_lossy(), staging)
                    .map_err(|error| error.to_string())
            }
        };
        if let Err(note) = result {
            notes.push(note);
        }
    }
    notes
}

async fn verify_entries(
    prefix: &Path,
    new: &[Command],
    version: &str,
    cancel: &CancellationToken,
) -> Result<(), String> {
    for command in new {
        let path = prefix.join("bin").join(&command.name);
        let reported = reported_version(&path, cancel).await?;
        if reported != version {
            return Err(format!(
                "{} reports {reported} after the switch, not {}",
                path.display(),
                version
            ));
        }
    }
    Ok(())
}

const CHECK_TIMEOUT: Duration = Duration::from_secs(30);

async fn reported_version(command: &Path, cancel: &CancellationToken) -> Result<String, String> {
    let mut request = tokio::process::Command::new(command);
    request.arg("--version").stdin(std::process::Stdio::null());
    let mut tree = ProcessTree::spawn(request)
        .map_err(|error| format!("cannot run {}: {error}", command.display()))?;
    let mut stdout = tree.stdout();
    let mut stderr = tree.stderr();
    let mut printed = Vec::new();
    let mut errors = Vec::new();
    let read = async {
        let (status, _, _) = tokio::try_join!(
            tree.wait(),
            stdout.read_to_end(&mut printed),
            stderr.read_to_end(&mut errors),
        )?;
        Ok::<_, std::io::Error>(status)
    };
    let (status, unverified) = tokio::select! {
        biased;
        () = cancel.cancelled() => (None, Some(INTERRUPTED.to_owned())),
        check = tokio::time::timeout(CHECK_TIMEOUT, read) => match check {
            Ok(Ok(status)) => (Some(status), None),
            Ok(Err(error)) => (
                None,
                Some(format!("cannot run {}: {error}", command.display())),
            ),
            Err(_) => (
                None,
                Some(format!(
                    "{} --version did not answer within {}s, so it is unverified",
                    command.display(),
                    CHECK_TIMEOUT.as_secs()
                )),
            ),
        },
    };
    if let Some(error) = unverified {
        return match tree.terminate().await {
            Ok(()) => Err(error),
            Err(cleanup) => Err(format!("{error}; {cleanup}")),
        };
    }
    let status = status.expect("a finished check carries its exit status");
    if !status.success() {
        return Err(format!("{} --version failed ({status})", command.display()));
    }
    let text = String::from_utf8_lossy(&printed);
    text.lines()
        .rev()
        .find_map(|line| line.split_whitespace().next_back())
        .map(str::to_owned)
        .ok_or_else(|| format!("{} --version printed nothing", command.display()))
}

fn notes(notes: Vec<String>) -> String {
    if notes.is_empty() {
        String::new()
    } else {
        format!("; {}", notes.join("; "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::{Manager, Recovery};
    use serde_json::json;

    fn declared(manifest: serde_json::Value) -> Vec<String> {
        let name = manifest
            .get("name")
            .and_then(|name| name.as_str())
            .map(str::to_owned);
        normalized_commands(&manifest, name.as_deref())
    }

    fn set(manifest: serde_json::Value) -> Vec<String> {
        let mut commands = declared(manifest);
        commands.sort();
        commands
    }

    fn staged_payload(staged: &Path, version: &str, store_formats: &[u32]) -> Vec<Command> {
        let platform = match std::env::consts::OS {
            "macos" => "darwin",
            os => os,
        };
        let arch = match std::env::consts::ARCH {
            "aarch64" => "arm64",
            "x86_64" => "x64",
            arch => arch,
        };
        let platform = format!("{platform}-{arch}");
        let payload = staged
            .join("node_modules")
            .join(format!("dimcode-{platform}"));
        std::fs::create_dir_all(payload.join("bin")).unwrap();
        std::fs::write(payload.join("bin/dimcode"), "").unwrap();
        std::fs::write(
            payload.join("release-manifest.json"),
            json!({
                "schemaVersion": 1, "platform": platform, "version": version,
                "storeFormats": store_formats
            })
            .to_string(),
        )
        .unwrap();
        vec![Command {
            name: "dima".to_owned(),
            file: "bin/dimcode.mjs".to_owned(),
        }]
    }

    fn recovery_install(directory: &Path, store_format: u32, skipped: Option<&str>) -> Install {
        Install {
            version: "0.1.0-alpha.1".to_owned(),
            program: directory.join("npm"),
            manager: Manager::Staged,
            directory: directory.to_path_buf(),
            package: "dimcode-alpha".to_owned(),
            recovery: Some(Recovery {
                store_format,
                skipped: skipped.map(str::to_owned),
            }),
        }
    }

    #[test]
    fn a_recovery_refuses_the_release_the_user_skipped() {
        let directory = tempfile::tempdir().unwrap();
        let staged = directory.path().join("staged");
        let version = "0.1.0-alpha.2";
        let format = 49;
        let commands = staged_payload(&staged, version, &[format]);
        let refused = verify_recovery(
            &recovery_install(directory.path(), format, Some(version)),
            &staged,
            version,
            &commands,
        )
        .unwrap_err();
        assert!(
            refused.contains(&format!("{version} is marked as skipped")),
            "{refused}"
        );
        assert!(
            refused.contains("the installation is unchanged"),
            "{refused}"
        );
        assert_eq!(
            verify_recovery(
                &recovery_install(directory.path(), format, Some("0.1.0-alpha.1")),
                &staged,
                version,
                &commands,
            ),
            Ok(()),
            "a skipped version newer than the staged one must not refuse it"
        );
    }

    #[test]
    fn a_string_bin_takes_the_package_name() {
        assert_eq!(
            declared(json!({"name": "dimcode-alpha", "bin": "bin/dimcode.mjs"})),
            ["dimcode-alpha"]
        );
        assert_eq!(
            declared(json!({"name": "@arcships/dim", "bin": "bin/dim"})),
            ["dim"]
        );
        assert!(declared(json!({"bin": "bin/dim"})).is_empty());
    }

    #[test]
    fn an_array_bin_takes_each_entrys_basename() {
        assert_eq!(
            declared(json!({"bin": ["bin/dim", "scripts/dima", "tools/"]})),
            ["dim", "dima", "tools"]
        );
    }

    #[test]
    fn an_object_bin_reads_separators_and_backslashes_in_a_key() {
        assert_eq!(
            declared(json!({"bin": {
                "../bin2/escape": "bin/launcher",
                "nested\\windows": "bin/launcher",
                "drive:name": "bin/launcher",
                "plain": "bin/launcher"
            }})),
            ["escape", "windows", "name", "plain"]
        );
    }

    #[test]
    fn a_dot_key_normalizes_to_nothing() {
        assert_eq!(
            set(json!({"bin": {
                ".": "bin/x",
                "..": "bin/x",
                "x/:": "bin/x",
                "y/\\": "bin/x",
                "z/a:": "bin/x",
                "keep": "bin/x"
            }})),
            ["a", "keep", "x", "y"]
        );
    }

    #[test]
    fn a_target_that_resolves_to_nothing_is_dropped() {
        assert_eq!(
            set(json!({"bin": {
                "t1": ".",
                "t2": "a/..",
                "t3": "../..",
                "t4": "./bin/x",
                "t5": "../bin/x",
                "t6": "/"
            }})),
            ["t4", "t5"]
        );
    }

    #[test]
    fn an_array_entry_that_normalizes_to_nothing_is_dropped() {
        assert_eq!(set(json!({"bin": ["a\\b", "x/:", "..", "c/."]})), ["b"]);
    }

    #[test]
    fn a_package_name_that_normalizes_to_nothing_is_dropped() {
        assert!(set(json!({"name": "..", "bin": "bin/x"})).is_empty());
    }

    #[test]
    fn a_key_or_a_value_that_normalizes_to_nothing_is_dropped() {
        assert_eq!(
            declared(json!({"bin": {
                "/": "bin/launcher",
                "ok": "/",
                "empty": "",
                "nested/": "bin/launcher"
            }})),
            ["nested"]
        );
    }
}
