pub(crate) mod mxc;
pub(crate) mod write_restricted;

use super::{
    HostPlatform, ProcessSpec, ProcessSpecError, ProcessTree, PtyProcessTree, PtySize,
    SandboxBackend, SandboxGrant, SpawnStdin, TemporaryDirectory, env_var,
};
use dim_agent_types::grant::{GrantKind, GrantMode};
use std::{
    ffi::OsString,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

pub(crate) use write_restricted::process::{SandboxedConPty, SandboxedProcess};

pub(crate) const WINDOWS_WRITE_RESTRICTED_REASON: &str = "Legacy Windows write-only sandbox is active; sensitive-read masking and kernel network-off require Windows 11 container isolation";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WindowsBackend {
    Mxc,
    WriteRestricted,
    Unavailable(&'static str),
}

pub(crate) struct WindowsSandboxPlan {
    pub(crate) strict: bool,
    pub(crate) network: bool,
    pub(crate) writable_dirs: Vec<(PathBuf, PathBuf)>,
    pub(crate) writable_files: Vec<(PathBuf, PathBuf)>,
    pub(crate) read_only_dirs: Vec<(PathBuf, PathBuf)>,
    pub(crate) read_only_files: Vec<(PathBuf, PathBuf)>,
    pub(crate) denied_dirs: Vec<PathBuf>,
    pub(crate) denied_files: Vec<PathBuf>,
    pub(crate) inner_read_only_dirs: Vec<(PathBuf, PathBuf)>,
    pub(crate) inner_read_only_files: Vec<(PathBuf, PathBuf)>,
    pub(crate) inner_writable_dirs: Vec<(PathBuf, PathBuf)>,
    pub(crate) inner_writable_files: Vec<(PathBuf, PathBuf)>,
    pub(crate) temp_dir: PathBuf,
    pub(crate) product_home: PathBuf,
    pub(crate) product_homes: Vec<PathBuf>,
}

pub(crate) struct WindowsSandboxLaunch {
    pub(crate) backend: WindowsBackend,
    pub(crate) plan: WindowsSandboxPlan,
}

pub(crate) fn probe_backend() -> WindowsBackend {
    match mxc::probe_host() {
        WindowsBackend::Mxc => WindowsBackend::Mxc,
        WindowsBackend::WriteRestricted => WindowsBackend::WriteRestricted,
        WindowsBackend::Unavailable(_) => write_restricted::probe_host(),
    }
}

pub(crate) fn maybe_run_helper() {
    mxc::maybe_run_helper();
}

pub(crate) fn pipe_reader_stream(mut reader: Box<dyn Read + Send>) -> DuplexStream {
    let (mut writer, stream) = tokio::io::duplex(64 * 1024);
    let handle = tokio::runtime::Handle::current();
    let _ = std::thread::Builder::new()
        .name("dim-win-pipe-r".into())
        .spawn(move || {
            let mut buffer = [0u8; 8192];
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => {
                        if handle.block_on(writer.write_all(&buffer[..count])).is_err() {
                            break;
                        }
                    }
                }
            }
            let _ = handle.block_on(writer.shutdown());
        });
    stream
}

pub(crate) fn pipe_writer_stream(mut writer: Box<dyn Write + Send>) -> DuplexStream {
    let (stream, mut reader) = tokio::io::duplex(64 * 1024);
    let handle = tokio::runtime::Handle::current();
    let _ = std::thread::Builder::new()
        .name("dim-win-pipe-w".into())
        .spawn(move || {
            let mut buffer = [0u8; 8192];
            loop {
                match handle.block_on(reader.read(&mut buffer)) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => {
                        if writer.write_all(&buffer[..count]).is_err() {
                            break;
                        }
                    }
                }
            }
            let _ = writer.flush();
        });
    stream
}

pub(crate) fn sandbox_backend(backend: WindowsBackend) -> SandboxBackend {
    match backend {
        WindowsBackend::Mxc => SandboxBackend::Available,
        WindowsBackend::WriteRestricted => SandboxBackend::WriteOnly {
            reason: WINDOWS_WRITE_RESTRICTED_REASON,
        },
        WindowsBackend::Unavailable(reason) => SandboxBackend::Unavailable { reason },
    }
}

pub(crate) fn product_home_dir(platform: &HostPlatform) -> PathBuf {
    if let Some(home) = &platform.product_home {
        return home.clone();
    }
    if let Some(dimcode_home) = env_var(&platform.env, "DIMCODE_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        return dimcode_home;
    }
    platform.home.join(".dimcode")
}

pub(crate) fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

pub(crate) fn normalize_path_key(path: &Path) -> String {
    let stripped = strip_verbatim_prefix(path);
    let mut normalized = stripped.to_string_lossy().replace('/', "\\");
    while normalized.len() > 3 && normalized.ends_with('\\') {
        normalized.pop();
    }
    normalized.to_ascii_lowercase()
}

fn push_unique(list: &mut Vec<(PathBuf, PathBuf)>, entry: (PathBuf, PathBuf)) {
    if !list.contains(&entry) {
        list.push(entry);
    }
}

async fn resolve_directory_roots(paths: &[PathBuf]) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    let mut directories = Vec::with_capacity(paths.len());
    for path in paths {
        if !path.is_absolute() {
            return Err(format!(
                "Isolation root must be absolute: {}",
                path.display()
            ));
        }
        let canonical = tokio::fs::canonicalize(path)
            .await
            .map_err(|error| format!("Isolation root {}: {error}", path.display()))?;
        let metadata = tokio::fs::metadata(&canonical)
            .await
            .map_err(|error| error.to_string())?;
        if !metadata.is_dir() {
            return Err(format!(
                "Writable isolation root must be a directory: {}",
                path.display()
            ));
        }
        let clean = strip_verbatim_prefix(&canonical);
        push_unique(&mut directories, (strip_verbatim_prefix(path), clean));
    }
    directories.sort_by_key(|(path, _)| path.components().count());
    Ok(directories)
}

async fn existing_roots(paths: &[PathBuf]) -> Vec<(PathBuf, PathBuf)> {
    let mut directories = Vec::new();
    for path in paths {
        if !path.is_absolute() {
            continue;
        }
        let Ok(canonical) = tokio::fs::canonicalize(path).await else {
            continue;
        };
        if tokio::fs::metadata(&canonical)
            .await
            .is_ok_and(|metadata| metadata.is_dir())
        {
            push_unique(
                &mut directories,
                (
                    strip_verbatim_prefix(path),
                    strip_verbatim_prefix(&canonical),
                ),
            );
        }
    }
    directories.sort_by_key(|(path, _)| path.components().count());
    directories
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

#[derive(Default)]
struct ResolvedGrants {
    read_dirs: Vec<(PathBuf, PathBuf)>,
    read_files: Vec<(PathBuf, PathBuf)>,
    write_dirs: Vec<(PathBuf, PathBuf)>,
    write_files: Vec<(PathBuf, PathBuf)>,
}

async fn resolve_sandbox_grants(
    platform: &HostPlatform,
    grants: &[SandboxGrant],
    allow_missing: bool,
) -> ResolvedGrants {
    let mut resolved = ResolvedGrants::default();
    for grant in grants {
        let path = PathBuf::from(&grant.path);
        if !path.is_absolute() {
            continue;
        }
        if grant.mode == GrantMode::Write
            && super::is_platform_protected_product_home_grant_write(platform, &path)
        {
            continue;
        }
        let Ok(canonical) = crate::workspace_tools::files::canonical_prefix(path.clone()) else {
            continue;
        };
        if grant.mode == GrantMode::Write
            && super::is_platform_protected_product_home_grant_write(platform, &canonical)
        {
            continue;
        }
        let entry = (
            strip_verbatim_prefix(&path),
            strip_verbatim_prefix(&canonical),
        );
        match tokio::fs::metadata(&canonical).await {
            Ok(metadata) => match (grant.kind, grant.mode) {
                (GrantKind::Dir, GrantMode::Read) if metadata.is_dir() => {
                    push_unique(&mut resolved.read_dirs, entry);
                }
                (GrantKind::Dir, GrantMode::Write) if metadata.is_dir() => {
                    push_unique(&mut resolved.write_dirs, entry);
                }
                (GrantKind::File, GrantMode::Read) if metadata.is_file() => {
                    push_unique(&mut resolved.read_files, entry);
                }
                (GrantKind::File, GrantMode::Write) if metadata.is_file() => {
                    push_unique(&mut resolved.write_files, entry);
                }
                _ => {}
            },
            Err(error) if allow_missing && error.kind() == io::ErrorKind::NotFound => {
                if tokio::fs::symlink_metadata(&canonical)
                    .await
                    .is_err_and(|err| err.kind() == io::ErrorKind::NotFound)
                {
                    match (grant.kind, grant.mode) {
                        (GrantKind::Dir, GrantMode::Read) => {
                            push_unique(&mut resolved.read_dirs, entry);
                        }
                        (GrantKind::Dir, GrantMode::Write) => {
                            push_unique(&mut resolved.write_dirs, entry);
                        }
                        (GrantKind::File, GrantMode::Read) => {
                            push_unique(&mut resolved.read_files, entry);
                        }
                        (GrantKind::File, GrantMode::Write) => {
                            push_unique(&mut resolved.write_files, entry);
                        }
                    }
                }
            }
            Err(_) => {}
        }
    }
    resolved
        .read_dirs
        .sort_by_key(|(path, _)| path.components().count());
    resolved
        .write_dirs
        .sort_by_key(|(path, _)| path.components().count());
    resolved
}

struct SensitiveDenylist {
    dirs: Vec<PathBuf>,
    files: Vec<PathBuf>,
}

impl SensitiveDenylist {
    fn contains_dir(&self, dest: &Path, src: &Path) -> bool {
        let dest_key = normalize_path_key(dest);
        let src_key = normalize_path_key(src);
        self.dirs.iter().any(|dir| {
            let dir_key = normalize_path_key(dir);
            path_key_starts_with(&dest_key, &dir_key) || path_key_starts_with(&src_key, &dir_key)
        })
    }

    fn contains_file(&self, dest: &Path, src: &Path) -> bool {
        let dest_key = normalize_path_key(dest);
        let src_key = normalize_path_key(src);
        self.contains_dir(dest, src)
            || self.files.iter().any(|file| {
                let file_key = normalize_path_key(file);
                dest_key == file_key || src_key == file_key
            })
    }
}

fn path_key_starts_with(path: &str, prefix: &str) -> bool {
    if path == prefix {
        return true;
    }
    let Some(rest) = path.strip_prefix(prefix) else {
        return false;
    };
    prefix.ends_with('\\') || rest.starts_with('\\')
}

async fn compact_sensitive_denylist(
    platform: &HostPlatform,
    env: &[(OsString, OsString)],
    workspaces: &[(PathBuf, PathBuf)],
    product_homes: &[PathBuf],
) -> SensitiveDenylist {
    let mut homes: Vec<PathBuf> = Vec::new();
    let mut push_home = |path: PathBuf| {
        if path.is_absolute()
            && !homes
                .iter()
                .any(|existing| normalize_path_key(existing) == normalize_path_key(&path))
        {
            homes.push(path);
        }
    };
    for key in ["USERPROFILE", "HOME"] {
        if let Some(value) = env_var(env, key).filter(|value| !value.is_empty()) {
            push_home(PathBuf::from(value));
        }
    }
    push_home(platform.home.clone());
    if let Some(process_home) = platform.process_home() {
        push_home(process_home.to_path_buf());
    }

    let mut candidate_dirs: Vec<PathBuf> = product_homes.to_vec();
    let mut candidate_files = Vec::new();
    if let Some(xdg_config) = env_var(env, "XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        candidate_dirs.push(xdg_config.join("gh"));
        candidate_dirs.push(xdg_config.join("gcloud"));
    }
    for home in &homes {
        for rel in [".ssh", ".aws", ".gnupg", ".kube", ".azure", ".terraform.d"] {
            candidate_dirs.push(home.join(rel));
        }
        candidate_dirs.push(home.join(".config").join("gh"));
        candidate_dirs.push(home.join(".config").join("gcloud"));
        let local_app_data = home.join("AppData").join("Local");
        let roaming_app_data = home.join("AppData").join("Roaming");
        for rel in [
            r"Google\Chrome\User Data",
            r"Microsoft\Edge\User Data",
            r"BraveSoftware\Brave-Browser\User Data",
            r"Chromium\User Data",
            r"Vivaldi\User Data",
        ] {
            candidate_dirs.push(local_app_data.join(rel));
        }
        candidate_dirs.push(roaming_app_data.join("Mozilla").join("Firefox"));
        candidate_dirs.push(roaming_app_data.join("Opera Software"));
        candidate_dirs.push(roaming_app_data.join("GitHub CLI"));
        candidate_dirs.push(roaming_app_data.join("gcloud"));
        candidate_files.extend([
            home.join(".netrc"),
            home.join(".git-credentials"),
            home.join(".npmrc"),
            home.join(".cargo").join("credentials.toml"),
            home.join(".cargo").join("credentials"),
            home.join(".pypirc"),
            home.join(".docker").join("config.json"),
            home.join(".terraformrc"),
        ]);
    }
    if let Some(local) = env_var(env, "LOCALAPPDATA")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        for rel in [
            r"Google\Chrome\User Data",
            r"Microsoft\Edge\User Data",
            r"BraveSoftware\Brave-Browser\User Data",
            r"Chromium\User Data",
            r"Vivaldi\User Data",
        ] {
            candidate_dirs.push(local.join(rel));
        }
    }
    if let Some(roaming) = env_var(env, "APPDATA")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        candidate_dirs.push(roaming.join("Mozilla").join("Firefox"));
        candidate_dirs.push(roaming.join("Opera Software"));
        candidate_dirs.push(roaming.join("GitHub CLI"));
        candidate_dirs.push(roaming.join("gcloud"));
    }
    if let Some(docker_config) = env_var(env, "DOCKER_CONFIG")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        candidate_files.push(docker_config.join("config.json"));
    }
    candidate_files.extend(super::protected_files(platform));

    let is_workspace_exact = |candidate: &Path| {
        let key = normalize_path_key(candidate);
        workspaces
            .iter()
            .any(|(dest, src)| normalize_path_key(dest) == key || normalize_path_key(src) == key)
    };
    let is_product_home = |candidate: &Path| {
        let key = normalize_path_key(candidate);
        product_homes
            .iter()
            .any(|home| normalize_path_key(home) == key)
    };

    let mut dirs: Vec<PathBuf> = Vec::new();
    for path in candidate_dirs {
        if !path.is_absolute() {
            continue;
        }
        let canonical = tokio::fs::canonicalize(&path)
            .await
            .ok()
            .or_else(|| crate::workspace_tools::files::canonical_prefix(path.clone()).ok())
            .map(|resolved| strip_verbatim_prefix(&resolved));
        for target in std::iter::once(strip_verbatim_prefix(&path)).chain(canonical) {
            if !is_product_home(&target) && is_workspace_exact(&target) {
                continue;
            }
            let key = normalize_path_key(&target);
            if !dirs
                .iter()
                .any(|existing| normalize_path_key(existing) == key)
            {
                dirs.push(target);
            }
        }
    }
    dirs.sort_by_key(|path| path.components().count());

    let mut files: Vec<PathBuf> = Vec::new();
    for path in candidate_files {
        if !path.is_absolute() {
            continue;
        }
        let canonical = tokio::fs::canonicalize(&path)
            .await
            .ok()
            .or_else(|| crate::workspace_tools::files::canonical_prefix(path.clone()).ok())
            .map(|resolved| strip_verbatim_prefix(&resolved));
        for target in std::iter::once(strip_verbatim_prefix(&path)).chain(canonical) {
            let key = normalize_path_key(&target);
            if !files
                .iter()
                .any(|existing| normalize_path_key(existing) == key)
            {
                files.push(target);
            }
        }
    }

    SensitiveDenylist { dirs, files }
}

async fn temporary_directory(name: &str) -> io::Result<TemporaryDirectory> {
    let parent = strip_verbatim_prefix(&tokio::fs::canonicalize(std::env::temp_dir()).await?);
    let path = parent.join(name);
    tokio::fs::create_dir(&path).await?;
    Ok(TemporaryDirectory { path, stubs: None })
}

pub(crate) async fn prepare_plan(
    platform: &HostPlatform,
    mut spec: ProcessSpec,
    workspaces: &[PathBuf],
    output_dir: Option<&Path>,
    grants: &[SandboxGrant],
    settings: &crate::execution_settings::Switches,
    backend: WindowsBackend,
) -> Result<(ProcessSpec, TemporaryDirectory, WindowsSandboxLaunch), ProcessSpecError> {
    let invalid = |reason| ProcessSpecError {
        code: "isolation_config_invalid",
        reason,
    };
    let workspace_dirs = resolve_directory_roots(workspaces).await.map_err(invalid)?;
    let output_dirs = match output_dir {
        Some(dir) => resolve_directory_roots(&[dir.to_path_buf()])
            .await
            .map_err(invalid)?,
        None => Vec::new(),
    };
    let product_homes: Vec<PathBuf> = super::protected_product_homes(platform)
        .into_iter()
        .map(|home| strip_verbatim_prefix(&home))
        .collect();
    let toolchain_dirs = existing_roots(&toolchain_roots(platform)).await;
    let strict = platform.has_strict_boundary();

    let name = format!("dim-isolated-{}", uuid::Uuid::new_v4().simple());
    let temporary = temporary_directory(&name).await.map_err(|error| ProcessSpecError {
        code: "isolation_unavailable",
        reason: format!(
            "Isolated temporary directory: {error}; turn the sandbox off in /settings > Command sandbox"
        ),
    })?;
    let temp_dir = temporary.path.clone();

    let mut writable_dirs = Vec::new();
    let mut writable_files = Vec::new();
    let mut read_only_dirs = Vec::new();
    let mut denied_dirs = Vec::new();
    let mut denied_files = Vec::new();
    let mut inner_read_only_dirs = Vec::new();
    let mut inner_read_only_files = Vec::new();
    let mut inner_writable_dirs = Vec::new();
    let mut inner_writable_files = Vec::new();

    if strict {
        for entry in workspace_dirs {
            push_unique(&mut writable_dirs, entry);
        }
        for entry in output_dirs {
            push_unique(&mut writable_dirs, entry);
        }
        push_unique(&mut writable_dirs, (temp_dir.clone(), temp_dir.clone()));
        for entry in toolchain_dirs {
            push_unique(&mut read_only_dirs, entry);
        }
    } else {
        let sensitive =
            compact_sensitive_denylist(platform, &spec.env, &workspace_dirs, &product_homes).await;
        let resolved_grants =
            resolve_sandbox_grants(platform, grants, backend == WindowsBackend::Mxc).await;

        let is_inside_product_home = |dest: &Path, src: &Path| {
            let dest_key = normalize_path_key(dest);
            let src_key = normalize_path_key(src);
            product_homes.iter().any(|home| {
                let home_key = normalize_path_key(home);
                path_key_starts_with(&dest_key, &home_key)
                    || path_key_starts_with(&src_key, &home_key)
            })
        };
        let is_strict_child_of_product_home = |dest: &Path, src: &Path| {
            let dest_key = normalize_path_key(dest);
            let src_key = normalize_path_key(src);
            product_homes.iter().any(|home| {
                let home_key = normalize_path_key(home);
                (path_key_starts_with(&dest_key, &home_key) && dest_key != home_key)
                    || (path_key_starts_with(&src_key, &home_key) && src_key != home_key)
            })
        };

        for (dest, src) in workspace_dirs {
            if is_inside_product_home(&dest, &src) {
                if super::is_managed_worktree_path(platform, &src)
                    || super::is_managed_worktree_path(platform, &dest)
                {
                    push_unique(&mut inner_writable_dirs, (dest, src));
                }
            } else if sensitive.contains_dir(&dest, &src) {
                push_unique(&mut inner_writable_dirs, (dest, src));
            } else {
                push_unique(&mut writable_dirs, (dest, src));
            }
        }
        for (dest, src) in output_dirs {
            if is_inside_product_home(&dest, &src) {
                if is_strict_child_of_product_home(&dest, &src) {
                    push_unique(&mut inner_writable_dirs, (dest, src));
                }
            } else if sensitive.contains_dir(&dest, &src) {
                push_unique(&mut inner_writable_dirs, (dest, src));
            } else {
                push_unique(&mut writable_dirs, (dest, src));
            }
        }
        let temp_entry = (temp_dir.clone(), temp_dir.clone());
        if sensitive.contains_dir(&temp_entry.0, &temp_entry.1) {
            push_unique(&mut inner_writable_dirs, temp_entry);
        } else {
            push_unique(&mut writable_dirs, temp_entry);
        }
        for entry in toolchain_dirs {
            push_unique(&mut inner_read_only_dirs, entry);
        }
        for entry in resolved_grants.read_dirs {
            push_unique(&mut inner_read_only_dirs, entry);
        }
        for entry in resolved_grants.read_files {
            push_unique(&mut inner_read_only_files, entry);
        }
        for (dest, src) in resolved_grants.write_dirs {
            if sensitive.contains_dir(&dest, &src) {
                push_unique(&mut inner_writable_dirs, (dest, src));
            } else {
                push_unique(&mut writable_dirs, (dest, src));
            }
        }
        for (dest, src) in resolved_grants.write_files {
            if sensitive.contains_file(&dest, &src) {
                push_unique(&mut inner_writable_files, (dest, src));
            } else {
                push_unique(&mut writable_files, (dest, src));
            }
        }
        denied_dirs = sensitive.dirs;
        denied_files = sensitive.files;
    }
    writable_dirs.sort_by_key(|(path, _)| path.components().count());
    read_only_dirs.sort_by_key(|(path, _)| path.components().count());
    inner_read_only_dirs.sort_by_key(|(path, _)| path.components().count());
    inner_writable_dirs.sort_by_key(|(path, _)| path.components().count());

    spec.env.retain(|(name, value)| {
        !super::env_name_eq(name, "TEMP")
            && !super::env_name_eq(name, "TMP")
            && !super::env_name_eq(name, "TMPDIR")
            && super::is_agent_allowed_env(name, value, &settings.env)
    });
    for key in ["TEMP", "TMP", "TMPDIR"] {
        spec.env
            .push((key.into(), temp_dir.clone().into_os_string()));
    }

    let product_home = strip_verbatim_prefix(&product_home_dir(platform));
    let plan = WindowsSandboxPlan {
        strict,
        network: settings.network,
        writable_dirs,
        writable_files,
        read_only_dirs,
        read_only_files: Vec::new(),
        denied_dirs,
        denied_files,
        inner_read_only_dirs,
        inner_read_only_files,
        inner_writable_dirs,
        inner_writable_files,
        temp_dir,
        product_home,
        product_homes,
    };
    Ok((spec, temporary, WindowsSandboxLaunch { backend, plan }))
}

pub(crate) fn spawn_tree(
    spec: ProcessSpec,
    launch: WindowsSandboxLaunch,
    stdin: SpawnStdin,
) -> io::Result<ProcessTree> {
    match launch.backend {
        WindowsBackend::Mxc => mxc::spawn_tree(spec, &launch.plan, stdin),
        WindowsBackend::WriteRestricted => write_restricted::spawn_tree(spec, launch.plan, stdin),
        WindowsBackend::Unavailable(reason) => {
            Err(io::Error::new(io::ErrorKind::PermissionDenied, reason))
        }
    }
}

pub(crate) fn spawn_pty(
    spec: ProcessSpec,
    launch: WindowsSandboxLaunch,
    size: PtySize,
    helper_exe: Option<&Path>,
) -> io::Result<PtyProcessTree> {
    match launch.backend {
        WindowsBackend::Mxc => mxc::spawn_pty(spec, &launch.plan, size, helper_exe),
        WindowsBackend::WriteRestricted => write_restricted::spawn_pty(spec, launch.plan, size),
        WindowsBackend::Unavailable(reason) => {
            Err(io::Error::new(io::ErrorKind::PermissionDenied, reason))
        }
    }
}
