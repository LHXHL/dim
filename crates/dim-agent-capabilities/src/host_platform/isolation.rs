use super::{
    ENVIRONMENT, HostPlatform, Isolation, ProcessSpec, ProcessSpecError, SystemServices,
    TemporaryDirectory,
};
use std::path::Path;
use std::{ffi::OsString, path::PathBuf};

#[cfg(not(target_os = "macos"))]
pub(super) const BWRAP_UNAVAILABLE: &str = "bubblewrap (bwrap) is not installed on the captured host PATH. Install bubblewrap, or select Off in /settings > Process isolation";

#[cfg(not(target_os = "macos"))]
pub(super) fn bubblewrap(env: &[(OsString, OsString)]) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    super::path_entries(env)
        .into_iter()
        .map(|path| path.join("bwrap"))
        .find(|path| {
            std::fs::metadata(path)
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

pub(super) async fn roots(
    paths: Vec<PathBuf>,
    files: bool,
) -> Result<(Vec<(PathBuf, PathBuf)>, Vec<(PathBuf, PathBuf)>), String> {
    let mut directories = Vec::with_capacity(paths.len());
    let mut regular = Vec::new();
    for path in paths {
        if !path.is_absolute() {
            return Err(format!(
                "Isolation root must be absolute: {}",
                path.display()
            ));
        }
        let canonical = tokio::fs::canonicalize(&path)
            .await
            .map_err(|error| format!("Isolation root {}: {error}", path.display()))?;
        let metadata = tokio::fs::metadata(&canonical)
            .await
            .map_err(|error| error.to_string())?;
        if metadata.is_dir() {
            directories.push((path, canonical));
        } else if files && metadata.is_file() {
            regular.push((path, canonical));
        } else if files {
            return Err(format!(
                "Read-only isolation root must be a directory or a regular file: {}",
                path.display()
            ));
        } else {
            return Err(format!(
                "Writable isolation root must be a directory: {}",
                path.display()
            ));
        }
    }
    directories.sort_by_key(|(path, _)| path.components().count());
    Ok((directories, regular))
}

pub(super) fn validate_overlap(
    read_only: &[(PathBuf, PathBuf)],
    read_only_files: &[(PathBuf, PathBuf)],
    writable: &[(PathBuf, PathBuf)],
) -> Result<(), String> {
    if read_only
        .iter()
        .chain(read_only_files)
        .any(|(read_path, read)| {
            writable.iter().any(|(write_path, write)| {
                read.starts_with(write) || read_path.starts_with(write_path)
            })
        })
    {
        return Err("A read-only isolation root cannot equal or be inside a writable root".into());
    }
    Ok(())
}

impl HostPlatform {
    pub(super) async fn prepare_isolated_process(
        &self,
        mut spec: ProcessSpec,
        workspaces: &[PathBuf],
        output_dir: Option<&Path>,
    ) -> Result<(ProcessSpec, Option<TemporaryDirectory>, Option<Isolation>), ProcessSpecError>
    {
        let invalid = |reason| ProcessSpecError {
            code: "isolation_config_invalid",
            reason,
        };
        let settings = self.execution_settings().await?;
        if !settings.sandbox {
            return Ok((spec, None, None));
        }
        let mut read_only_paths = baseline_read_paths(self, &spec.env)
            .await
            .map_err(invalid)?;
        read_only_paths.extend(toolchain_roots(self));
        read_only_paths.sort();
        read_only_paths.dedup();
        #[cfg(target_os = "macos")]
        let default_files = git_configuration(ENVIRONMENT, &spec.env).await;
        #[cfg(not(target_os = "macos"))]
        let default_files = Vec::new();
        let (read_only, mut read_only_files) =
            roots(read_only_paths, true).await.map_err(invalid)?;
        let writable_paths: Vec<PathBuf> = workspaces
            .iter()
            .map(PathBuf::as_path)
            .chain(output_dir)
            .map(Path::to_path_buf)
            .collect();
        let (mut writable, _) = roots(writable_paths, false).await.map_err(invalid)?;
        validate_overlap(&read_only, &read_only_files, &writable).map_err(invalid)?;
        read_only_files.extend(default_files);
        spec.env
            .retain(|(name, _)| ENVIRONMENT.iter().any(|allowed| name == allowed));
        let temporary = if cfg!(target_os = "macos") {
            let temporary = temporary_directory()
                .await
                .map_err(|error| ProcessSpecError {
                    code: "isolation_unavailable",
                    reason: format!(
                        "Isolated temporary directory: {error}; select Off in /settings > Process isolation"
                    ),
                })?;
            writable.push((temporary.0.clone(), temporary.0.clone()));
            spec.env.retain(|(name, _)| name != "TMPDIR");
            spec.env
                .push(("TMPDIR".into(), temporary.0.clone().into_os_string()));
            Some(temporary)
        } else {
            None
        };
        let spec = prepare(
            self,
            spec,
            &read_only,
            &read_only_files,
            &writable,
            settings.network,
            SystemServices::None,
        )?;
        Ok((spec, temporary, Some(Isolation)))
    }
}

fn toolchain_roots(platform: &HostPlatform) -> Vec<PathBuf> {
    let runtimes = platform.home.join("runtimes");
    let mut roots: Vec<PathBuf> = Vec::new();
    for toolchain in platform.installed_toolchains() {
        let root = toolchain.root;
        if root == platform.home || root == runtimes || !root.is_dir() {
            continue;
        }
        if !roots.iter().any(|known| known == &root) {
            roots.push(root);
        }
    }
    roots
}

pub(super) async fn baseline_read_paths(
    platform: &HostPlatform,
    #[cfg_attr(
        not(target_os = "macos"),
        expect(
            unused_variables,
            reason = "only the macOS branch reads the environment"
        )
    )]
    env: &[(OsString, OsString)],
) -> Result<Vec<PathBuf>, String> {
    let mut installed = Vec::new();
    for path in &platform.platform_roots {
        match tokio::fs::metadata(path).await {
            Ok(_) => installed.push(path.clone()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!("System isolation root {}: {error}", path.display()));
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        let developer = received(ENVIRONMENT, env, "DEVELOPER_DIR")
            .unwrap_or_else(|| "/var/select/developer_dir".into());
        if developer.is_absolute()
            && tokio::fs::metadata(&developer)
                .await
                .is_ok_and(|metadata| metadata.is_dir())
        {
            installed.push(developer);
        }
    }
    Ok(installed)
}

#[cfg(target_os = "macos")]
fn received(environment: &[&str], env: &[(OsString, OsString)], name: &str) -> Option<PathBuf> {
    if !environment.contains(&name) {
        return None;
    }
    env.iter()
        .rev()
        .find(|(key, _)| key == name)
        .map(|(_, value)| PathBuf::from(value))
        .filter(|value| !value.as_os_str().is_empty())
}

#[cfg(target_os = "macos")]
async fn git_configuration(
    environment: &[&str],
    env: &[(OsString, OsString)],
) -> Vec<(PathBuf, PathBuf)> {
    let home = received(environment, env, "HOME");
    let config = received(environment, env, "XDG_CONFIG_HOME")
        .or_else(|| home.as_ref().map(|home| home.join(".config")));
    let mut files = Vec::new();
    for path in home
        .map(|home| home.join(".gitconfig"))
        .into_iter()
        .chain(config.into_iter().flat_map(|config| {
            ["config", "ignore", "attributes"].map(|name| config.join("git").join(name))
        }))
        .filter(|path| path.is_absolute())
    {
        if let Ok(canonical) = tokio::fs::canonicalize(&path).await
            && tokio::fs::metadata(&canonical)
                .await
                .is_ok_and(|metadata| metadata.is_file())
        {
            files.push((path, canonical));
        }
    }
    files
}

async fn temporary_directory() -> std::io::Result<TemporaryDirectory> {
    let parent = tokio::fs::canonicalize(std::env::temp_dir()).await?;
    let path = parent.join(format!("dim-isolated-{}", uuid::Uuid::new_v4().simple()));
    tokio::fs::DirBuilder::new()
        .mode(0o700)
        .create(&path)
        .await?;
    Ok(TemporaryDirectory(path))
}

#[cfg(target_os = "macos")]
pub(super) fn prepare(
    _host: &HostPlatform,
    mut spec: ProcessSpec,
    read_only: &[(PathBuf, PathBuf)],
    read_only_files: &[(PathBuf, PathBuf)],
    writable: &[(PathBuf, PathBuf)],
    network: bool,
    services: SystemServices,
) -> Result<ProcessSpec, ProcessSpecError> {
    let mut profile = String::from(
        "(version 1)(deny default)(allow process*)(allow sysctl-read)\
         (allow file-read* (literal \"/\") (literal \"/dev/random\") (literal \"/dev/urandom\"))\
         (allow file-read* file-write* (literal \"/dev/null\"))",
    );
    for command in [
        libc::TIOCGETD,
        libc::TIOCGETA,
        libc::TIOCSETA,
        libc::TIOCSETAW,
        libc::TIOCSETAF,
        libc::TIOCGWINSZ,
        libc::TIOCSWINSZ,
        libc::TIOCGPGRP,
        libc::TIOCSPGRP,
    ] {
        profile.push_str(&format!(
            "(allow file-ioctl (require-all (regex #\"^/dev/(ttys[0-9]+|tty)$\") (ioctl-command {command})))"
        ));
    }
    let mut args: Vec<OsString> = Vec::new();
    for (index, ((destination, source), write, filter)) in read_only
        .iter()
        .map(|root| (root, false, "subpath"))
        .chain(read_only_files.iter().map(|file| (file, false, "literal")))
        .chain(writable.iter().map(|root| (root, true, "subpath")))
        .enumerate()
    {
        for (alias, path) in std::iter::once(source)
            .chain((destination != source).then_some(destination))
            .enumerate()
        {
            let name = format!("ROOT_{index}_{alias}");
            let mut parameter = OsString::from(format!("{name}="));
            parameter.push(path);
            args.extend(["-D".into(), parameter]);
            profile.push_str(&format!(
                "(allow file-read* {}({filter} (param \"{name}\")))\
                 (allow file-read-metadata (path-ancestors (param \"{name}\")))",
                if write { "file-write* " } else { "" }
            ));
            if write && services == SystemServices::OnDeviceRecognition {
                profile.push_str(&format!(
                    "(allow file-issue-extension (require-all (extension-class \
                     \"com.apple.app-sandbox.read\") (subpath (param \"{name}\"))))"
                ));
            }
            if network && filter == "subpath" {
                profile.push_str(&format!(
                    "(allow network-outbound (remote unix-socket (subpath (param \"{name}\"))))"
                ));
                if write {
                    profile.push_str(&format!(
                        "(allow network-bind network-inbound (local unix-socket (subpath (param \"{name}\"))))"
                    ));
                }
            }
        }
    }
    if services == SystemServices::OnDeviceRecognition {
        if let Some(directory) = spec.executable.parent() {
            let mut parameter = OsString::from("EXECUTABLE_DIR=");
            parameter.push(directory);
            args.extend(["-D".into(), parameter]);
            profile.push_str("(allow file-read-data (literal (param \"EXECUTABLE_DIR\")))");
        }
        profile.push_str(
            "(allow mach-lookup (global-name \"com.apple.appleneuralengine\"))\
             (allow iokit-open-user-client (iokit-user-client-class \"IOSurfaceRootUserClient\"))\
             (allow iokit-open-user-client (iokit-user-client-class \"H1xANELoadBalancerDirectPathClient\"))\
             (allow iokit-open-user-client (iokit-user-client-class \"AGXDeviceUserClient\"))",
        );
    }
    if network {
        profile.push_str(
            "(allow network* (local ip) (remote ip))\
             (allow file-read-metadata (literal \"/var\"))\
             (allow network-outbound (literal \"/private/var/run/mDNSResponder\"))",
        );
    }
    args.extend([
        "-p".into(),
        profile.into(),
        spec.executable.into_os_string(),
    ]);
    args.append(&mut spec.args);
    spec.executable = "/usr/bin/sandbox-exec".into();
    spec.args = args;
    Ok(spec)
}

#[cfg(not(target_os = "macos"))]
pub(super) fn prepare(
    host: &HostPlatform,
    mut spec: ProcessSpec,
    read_only: &[(PathBuf, PathBuf)],
    read_only_files: &[(PathBuf, PathBuf)],
    writable: &[(PathBuf, PathBuf)],
    network: bool,
    _services: SystemServices,
) -> Result<ProcessSpec, ProcessSpecError> {
    let executable = bubblewrap(&host.env).ok_or_else(|| ProcessSpecError {
        code: "isolation_unavailable",
        reason: BWRAP_UNAVAILABLE.into(),
    })?;
    let mut args: Vec<OsString> = [
        "--unshare-user",
        "--unshare-pid",
        "--unshare-ipc",
        "--unshare-uts",
        "--die-with-parent",
        "--cap-drop",
        "ALL",
    ]
    .into_iter()
    .map(Into::into)
    .collect();
    if !network {
        args.push("--unshare-net".into());
    }
    args.extend(binds(read_only, read_only_files, writable));
    args.extend([
        "--proc".into(),
        "/proc".into(),
        "--dev".into(),
        "/dev".into(),
        "--remount-ro".into(),
        "/".into(),
        "--chdir".into(),
        spec.cwd.as_os_str().into(),
        "--".into(),
        spec.executable.into_os_string(),
    ]);
    args.append(&mut spec.args);
    spec.executable = executable;
    spec.args = args;
    Ok(spec)
}

#[cfg(any(test, not(target_os = "macos")))]
fn binds(
    read_only: &[(PathBuf, PathBuf)],
    read_only_files: &[(PathBuf, PathBuf)],
    writable: &[(PathBuf, PathBuf)],
) -> Vec<OsString> {
    let mut args = Vec::new();
    for (flag, paths) in [
        ("--ro-bind", read_only),
        ("--ro-bind", read_only_files),
        ("--bind", writable),
    ] {
        for (destination, source) in paths {
            args.extend([
                flag.into(),
                source.as_os_str().into(),
                destination.as_os_str().into(),
            ]);
        }
    }
    args
}

#[cfg(test)]
#[tokio::test]
async fn bubblewrap_binds_file_roots_after_the_directories_that_contain_them() {
    let base = tokio::fs::canonicalize(std::env::temp_dir())
        .await
        .unwrap()
        .join(format!(
            "dim-isolation-binds-{}",
            uuid::Uuid::new_v4().simple()
        ));
    for directory in ["home/tools", "home/work", "dotfiles"] {
        std::fs::create_dir_all(base.join(directory)).unwrap();
    }
    for file in ["home/tools/config", "dotfiles/gitconfig"] {
        std::fs::write(base.join(file), "").unwrap();
    }
    std::os::unix::fs::symlink(
        base.join("dotfiles/gitconfig"),
        base.join("home/.gitconfig"),
    )
    .unwrap();
    let (read_only, read_only_files) = roots(
        ["home/tools/config", "home/tools", "home/.gitconfig", "home"]
            .map(|path| base.join(path))
            .into(),
        true,
    )
    .await
    .unwrap();
    let (writable, _) = roots(vec![base.join("home/work")], false).await.unwrap();
    let expected: Vec<OsString> = [
        ["--ro-bind", "home", "home"],
        ["--ro-bind", "home/tools", "home/tools"],
        ["--ro-bind", "home/tools/config", "home/tools/config"],
        ["--ro-bind", "dotfiles/gitconfig", "home/.gitconfig"],
        ["--bind", "home/work", "home/work"],
    ]
    .into_iter()
    .flat_map(|[flag, source, destination]| {
        [
            flag.into(),
            base.join(source).into_os_string(),
            base.join(destination).into_os_string(),
        ]
    })
    .collect();
    assert_eq!(binds(&read_only, &read_only_files, &writable), expected);
    std::fs::remove_dir_all(base).unwrap();
}

#[cfg(all(unix, not(target_os = "macos")))]
#[tokio::test]
async fn bubblewrap_unshares_the_network_only_when_the_switch_is_off() {
    use std::os::unix::fs::PermissionsExt;
    let base = tokio::fs::canonicalize(std::env::temp_dir())
        .await
        .unwrap()
        .join(format!(
            "dim-isolation-net-{}",
            uuid::Uuid::new_v4().simple()
        ));
    std::fs::create_dir_all(&base).unwrap();
    let bwrap = base.join("bwrap");
    std::fs::write(&bwrap, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&bwrap, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut host = HostPlatform::current(super::ShellStatus::Unavailable {
        code: "test",
        reason: String::new(),
    })
    .unwrap();
    host.env = vec![(OsString::from("PATH"), base.clone().into_os_string())];
    let spec = || ProcessSpec {
        executable: "/bin/true".into(),
        args: Vec::new(),
        cwd: "/".into(),
        env: Vec::new(),
    };
    let isolated = prepare(&host, spec(), &[], &[], &[], false, SystemServices::None).unwrap();
    assert!(
        isolated
            .args
            .iter()
            .any(|arg| arg.to_str() == Some("--unshare-net"))
    );
    let networked = prepare(&host, spec(), &[], &[], &[], true, SystemServices::None).unwrap();
    assert!(
        !networked
            .args
            .iter()
            .any(|arg| arg.to_str() == Some("--unshare-net"))
    );
    std::fs::remove_dir_all(base).unwrap();
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn seatbelt_allows_network_only_when_the_switch_is_on() {
    let host = HostPlatform::current(super::ShellStatus::Unavailable {
        code: "test",
        reason: String::new(),
    })
    .unwrap();
    let spec = || ProcessSpec {
        executable: "/bin/true".into(),
        args: Vec::new(),
        cwd: "/".into(),
        env: Vec::new(),
    };
    let isolated = prepare(&host, spec(), &[], &[], &[], false, SystemServices::None).unwrap();
    assert!(!isolated.args.iter().any(|arg| {
        arg.to_str()
            .is_some_and(|arg| arg.contains("(allow network*"))
    }));
    let networked = prepare(&host, spec(), &[], &[], &[], true, SystemServices::None).unwrap();
    assert!(networked.args.iter().any(|arg| {
        arg.to_str()
            .is_some_and(|arg| arg.contains("(allow network*"))
    }));
}

#[cfg(all(test, target_os = "macos"))]
fn profile_text(spec: &ProcessSpec) -> String {
    spec.args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn seatbelt_grants_on_device_recognition_services_only_when_asked() {
    let host = HostPlatform::current(super::ShellStatus::Unavailable {
        code: "test",
        reason: String::new(),
    })
    .unwrap();
    let spec = || ProcessSpec {
        executable: "/bin/true".into(),
        args: Vec::new(),
        cwd: "/".into(),
        env: Vec::new(),
    };
    let writable = vec![(PathBuf::from("/work"), PathBuf::from("/work"))];
    let open = prepare(
        &host,
        spec(),
        &[],
        &[],
        &writable,
        false,
        SystemServices::OnDeviceRecognition,
    )
    .unwrap();
    let text = profile_text(&open);
    for rule in [
        "(allow mach-lookup (global-name \"com.apple.appleneuralengine\"))",
        "(allow iokit-open-user-client (iokit-user-client-class \"IOSurfaceRootUserClient\"))",
        "(allow iokit-open-user-client (iokit-user-client-class \"H1xANELoadBalancerDirectPathClient\"))",
        "(allow iokit-open-user-client (iokit-user-client-class \"AGXDeviceUserClient\"))",
        "(allow file-read-data (literal (param \"EXECUTABLE_DIR\")))",
        "(allow file-issue-extension (require-all (extension-class \"com.apple.app-sandbox.read\") (subpath (param \"ROOT_0_0\"))))",
    ] {
        assert!(text.contains(rule), "missing rule: {rule}");
    }
    let closed = prepare(
        &host,
        spec(),
        &[],
        &[],
        &writable,
        false,
        SystemServices::None,
    )
    .unwrap();
    let text = profile_text(&closed);
    for rule in [
        "appleneuralengine",
        "iokit-open-user-client",
        "file-issue-extension",
        "EXECUTABLE_DIR",
    ] {
        assert!(
            !text.contains(rule),
            "rule present without the variant: {rule}"
        );
    }
}
