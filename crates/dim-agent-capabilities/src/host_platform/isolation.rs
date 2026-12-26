use super::{
    HostPlatform, LaunchBoundary, PreparedProcess, ProcessSpec, ProcessSpecError, SandboxGrant,
    SystemServices, TemporaryDirectory,
};
use dim_agent_types::grant::{GrantKind, GrantMode};
use std::path::Path;
use std::{ffi::OsString, path::PathBuf};

#[cfg(not(target_os = "macos"))]
pub(super) const BWRAP_UNAVAILABLE: &str = "bubblewrap (bwrap) is not installed on the captured host PATH. Install bubblewrap, or turn the sandbox off in /settings > Command sandbox";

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

async fn existing_roots(paths: &[PathBuf]) -> (Vec<(PathBuf, PathBuf)>, Vec<(PathBuf, PathBuf)>) {
    let mut directories = Vec::new();
    let mut regular = Vec::new();
    for path in paths {
        if !path.is_absolute() {
            continue;
        }
        let Ok(canonical) = tokio::fs::canonicalize(path).await else {
            continue;
        };
        let Ok(metadata) = tokio::fs::metadata(&canonical).await else {
            continue;
        };
        let entry = (path.clone(), canonical);
        if metadata.is_dir() {
            if !directories.contains(&entry) {
                directories.push(entry);
            }
        } else if metadata.is_file() && !regular.contains(&entry) {
            regular.push(entry);
        }
    }
    directories.sort_by_key(|(path, _)| path.components().count());
    (directories, regular)
}

#[derive(Default)]
struct ResolvedGrants {
    read_dirs: Vec<(PathBuf, PathBuf)>,
    read_files: Vec<(PathBuf, PathBuf)>,
    write_dirs: Vec<(PathBuf, PathBuf)>,
    write_files: Vec<(PathBuf, PathBuf)>,
}

fn push_unique(list: &mut Vec<(PathBuf, PathBuf)>, entry: (PathBuf, PathBuf)) {
    if !list.contains(&entry) {
        list.push(entry);
    }
}

async fn resolve_sandbox_grants(
    platform: &HostPlatform,
    grants: &[SandboxGrant],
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
        let entry = (path, canonical.clone());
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
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if tokio::fs::symlink_metadata(&canonical)
                    .await
                    .is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound)
                {
                    #[cfg(target_os = "macos")]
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
        self.dirs
            .iter()
            .any(|dir| dest.starts_with(dir) || src.starts_with(dir))
    }

    fn contains_file(&self, dest: &Path, src: &Path) -> bool {
        self.contains_dir(dest, src) || self.files.iter().any(|file| dest == file || src == file)
    }
}

#[derive(Default)]
struct ModelAMounts {
    outer_writable_dirs: Vec<(PathBuf, PathBuf)>,
    outer_writable_files: Vec<(PathBuf, PathBuf)>,
    inner_read_only_dirs: Vec<(PathBuf, PathBuf)>,
    inner_read_only_files: Vec<(PathBuf, PathBuf)>,
    inner_writable_dirs: Vec<(PathBuf, PathBuf)>,
    inner_writable_files: Vec<(PathBuf, PathBuf)>,
}

async fn compact_sensitive_denylist(
    platform: &HostPlatform,
    env: &[(OsString, OsString)],
    workspaces: &[(PathBuf, PathBuf)],
) -> SensitiveDenylist {
    let home = super::env_var(env, "HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| platform.home.clone());
    let xdg_config = super::env_var(env, "XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home.join(".config"));

    let mut homes = vec![home.clone()];
    if let Some(process_home) = platform.process_home()
        && process_home.is_absolute()
        && !homes.iter().any(|existing| existing == process_home)
    {
        homes.push(process_home.to_path_buf());
    }

    let product_homes = super::protected_product_homes(platform);
    let mut candidate_dirs: Vec<PathBuf> = product_homes.clone();
    candidate_dirs.push(xdg_config.join("gh"));
    candidate_dirs.push(xdg_config.join("gcloud"));
    let mut candidate_files = Vec::new();
    for home in &homes {
        for rel in [".ssh", ".aws", ".gnupg", ".kube", ".azure", ".terraform.d"] {
            candidate_dirs.push(home.join(rel));
        }
        candidate_dirs.push(home.join(".config").join("gh"));
        candidate_dirs.push(home.join(".config").join("gcloud"));

        #[cfg(target_os = "macos")]
        {
            let app_support = home.join("Library").join("Application Support");
            candidate_dirs.push(home.join("Library").join("Keychains"));
            candidate_dirs.push(home.join("Library").join("Safari"));
            for rel in [
                "Google/Chrome",
                "Chromium",
                "BraveSoftware",
                "Arc",
                "Firefox",
            ] {
                candidate_dirs.push(app_support.join(rel));
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            candidate_dirs.push(home.join(".local").join("share").join("keyrings"));
            candidate_dirs.push(home.join(".mozilla").join("firefox"));
            for rel in ["google-chrome", "chromium", "BraveSoftware"] {
                candidate_dirs.push(home.join(".config").join(rel));
            }
        }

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
    #[cfg(not(target_os = "macos"))]
    for rel in ["google-chrome", "chromium", "BraveSoftware"] {
        candidate_dirs.push(xdg_config.join(rel));
    }
    if let Some(docker_config) = super::env_var(env, "DOCKER_CONFIG")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        candidate_files.push(docker_config.join("config.json"));
    }
    candidate_files.extend(super::protected_files(platform));

    let is_workspace_exact = |candidate: &Path| {
        workspaces
            .iter()
            .any(|(dest, src)| dest == candidate || src == candidate)
    };
    let is_product_home = |candidate: &Path| product_homes.iter().any(|home| home == candidate);

    let mut dirs = Vec::new();
    for path in candidate_dirs {
        if !path.is_absolute() {
            continue;
        }
        let canonical = tokio::fs::canonicalize(&path)
            .await
            .ok()
            .or_else(|| crate::workspace_tools::files::canonical_prefix(path.clone()).ok());
        let targets = std::iter::once(path).chain(canonical);
        for target in targets {
            if !is_product_home(&target) && is_workspace_exact(&target) {
                continue;
            }
            if !dirs.contains(&target) {
                dirs.push(target);
            }
        }
    }
    dirs.sort_by_key(|path| path.components().count());

    let mut files = Vec::new();
    for path in candidate_files {
        if !path.is_absolute() {
            continue;
        }
        let canonical = tokio::fs::canonicalize(&path)
            .await
            .ok()
            .or_else(|| crate::workspace_tools::files::canonical_prefix(path.clone()).ok());
        for target in std::iter::once(path).chain(canonical) {
            if !files.contains(&target) {
                files.push(target);
            }
        }
    }

    SensitiveDenylist { dirs, files }
}

impl HostPlatform {
    pub(super) async fn prepare_isolated_process(
        &self,
        mut spec: ProcessSpec,
        workspaces: &[PathBuf],
        output_dir: Option<&Path>,
        grants: &[SandboxGrant],
    ) -> Result<PreparedProcess, ProcessSpecError> {
        let invalid = |reason| ProcessSpecError {
            code: "isolation_config_invalid",
            reason,
        };
        let settings = self.execution_settings().await?;
        if !settings.sandbox {
            return Ok(PreparedProcess::direct(spec));
        }
        match self.launch_boundary(&settings) {
            LaunchBoundary::Workspace | LaunchBoundary::WriteOnlyWorkspace => {}
            LaunchBoundary::StrictWorkspace => {
                return self
                    .prepare_strict_isolated_process(spec, workspaces, output_dir, &settings)
                    .await;
            }
            LaunchBoundary::Refused { reason } => {
                return Err(ProcessSpecError {
                    code: "isolation_unavailable",
                    reason: reason.into(),
                });
            }
            LaunchBoundary::Open => {
                spec.env.retain(|(name, value)| {
                    super::is_agent_allowed_env(name, value, &settings.env)
                });
                return Ok(PreparedProcess::direct(spec));
            }
        }

        let (workspace_dirs, _) = roots(workspaces.to_vec(), false).await.map_err(invalid)?;
        let output_dirs = match output_dir {
            Some(dir) => {
                roots(vec![dir.to_path_buf()], false)
                    .await
                    .map_err(invalid)?
                    .0
            }
            None => Vec::new(),
        };
        let product_homes = super::protected_product_homes(self);
        let sensitive = compact_sensitive_denylist(self, &spec.env, &workspace_dirs).await;
        let resolved_grants = resolve_sandbox_grants(self, grants).await;
        let (toolchain_dirs, _) = existing_roots(&toolchain_roots(self)).await;

        let name = format!("dim-isolated-{}", uuid::Uuid::new_v4().simple());
        let temporary = temporary_directory(&name, cfg!(not(target_os = "macos")))
            .await
            .map_err(|error| ProcessSpecError {
                code: "isolation_unavailable",
                reason: format!(
                    "Isolated temporary directory: {error}; turn the sandbox off in /settings > Command sandbox"
                ),
            })?;
        #[cfg(target_os = "macos")]
        let destination = temporary.path.clone();
        #[cfg(not(target_os = "macos"))]
        let destination = Path::new("/tmp").join(name);

        let is_inside_product_home = |dest: &Path, src: &Path| {
            product_homes
                .iter()
                .any(|home| dest.starts_with(home) || src.starts_with(home))
        };
        let is_strict_child_of_product_home = |dest: &Path, src: &Path| {
            product_homes.iter().any(|home| {
                (dest.starts_with(home) && dest != home) || (src.starts_with(home) && src != home)
            })
        };

        let mut mounts = ModelAMounts::default();
        for (dest, src) in workspace_dirs {
            if is_inside_product_home(&dest, &src) {
                if super::is_managed_worktree_path(self, &src)
                    || super::is_managed_worktree_path(self, &dest)
                {
                    push_unique(&mut mounts.inner_writable_dirs, (dest, src));
                }
            } else if sensitive.contains_dir(&dest, &src) {
                push_unique(&mut mounts.inner_writable_dirs, (dest, src));
            } else {
                push_unique(&mut mounts.outer_writable_dirs, (dest, src));
            }
        }
        for (dest, src) in output_dirs {
            if is_inside_product_home(&dest, &src) {
                if is_strict_child_of_product_home(&dest, &src) {
                    push_unique(&mut mounts.inner_writable_dirs, (dest, src));
                }
            } else if sensitive.contains_dir(&dest, &src) {
                push_unique(&mut mounts.inner_writable_dirs, (dest, src));
            } else {
                push_unique(&mut mounts.outer_writable_dirs, (dest, src));
            }
        }
        let temp_entry = (destination.clone(), temporary.path.clone());
        if sensitive.contains_dir(&temp_entry.0, &temp_entry.1) {
            push_unique(&mut mounts.inner_writable_dirs, temp_entry);
        } else {
            push_unique(&mut mounts.outer_writable_dirs, temp_entry);
        }
        for entry in toolchain_dirs {
            push_unique(&mut mounts.inner_read_only_dirs, entry);
        }
        for entry in resolved_grants.read_dirs {
            push_unique(&mut mounts.inner_read_only_dirs, entry);
        }
        for entry in resolved_grants.read_files {
            push_unique(&mut mounts.inner_read_only_files, entry);
        }
        for (dest, src) in resolved_grants.write_dirs {
            if sensitive.contains_dir(&dest, &src) {
                push_unique(&mut mounts.inner_writable_dirs, (dest, src));
            } else {
                push_unique(&mut mounts.outer_writable_dirs, (dest, src));
            }
        }
        for (dest, src) in resolved_grants.write_files {
            if sensitive.contains_file(&dest, &src) {
                push_unique(&mut mounts.inner_writable_files, (dest, src));
            } else {
                push_unique(&mut mounts.outer_writable_files, (dest, src));
            }
        }
        mounts
            .outer_writable_dirs
            .sort_by_key(|(path, _)| path.components().count());
        mounts
            .inner_read_only_dirs
            .sort_by_key(|(path, _)| path.components().count());
        mounts
            .inner_writable_dirs
            .sort_by_key(|(path, _)| path.components().count());

        spec.env.retain(|(name, value)| {
            name != "TMPDIR" && super::is_agent_allowed_env(name, value, &settings.env)
        });
        spec.env
            .push(("TMPDIR".into(), destination.into_os_string()));
        let spec = prepare_model_a(
            self,
            spec,
            &sensitive,
            &mounts,
            settings.network,
            temporary.stubs.as_deref(),
        )?;
        Ok(PreparedProcess::with_temporary(spec, Some(temporary)))
    }

    async fn prepare_strict_isolated_process(
        &self,
        mut spec: ProcessSpec,
        workspaces: &[PathBuf],
        output_dir: Option<&Path>,
        settings: &crate::execution_settings::Switches,
    ) -> Result<PreparedProcess, ProcessSpecError> {
        let invalid = |reason| ProcessSpecError {
            code: "isolation_config_invalid",
            reason,
        };
        let mut read_only_paths = baseline_read_paths(self, &spec.env)
            .await
            .map_err(invalid)?;
        read_only_paths.extend(toolchain_roots(self));
        read_only_paths.sort();
        read_only_paths.dedup();
        #[cfg(target_os = "macos")]
        let default_files = git_configuration(super::ENVIRONMENT, &spec.env).await;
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
        let name = format!("dim-isolated-{}", uuid::Uuid::new_v4().simple());
        let temporary = temporary_directory(&name, false).await.map_err(|error| {
            ProcessSpecError {
                code: "isolation_unavailable",
                reason: format!(
                    "Isolated temporary directory: {error}; turn the sandbox off in /settings > Command sandbox"
                ),
            }
        })?;
        #[cfg(target_os = "macos")]
        let destination = temporary.path.clone();
        #[cfg(not(target_os = "macos"))]
        let destination = Path::new("/").join(name);
        writable.push((destination.clone(), temporary.path.clone()));
        spec.env.retain(|(name, value)| {
            name != "TMPDIR" && super::is_agent_allowed_env(name, value, &settings.env)
        });
        spec.env
            .push(("TMPDIR".into(), destination.into_os_string()));
        let spec = prepare(
            self,
            spec,
            &read_only,
            &read_only_files,
            &writable,
            settings.network,
            SystemServices::None,
        )?;
        Ok(PreparedProcess::with_temporary(spec, Some(temporary)))
    }
}

fn validate_overlap(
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
        let developer = received(super::ENVIRONMENT, env, "DEVELOPER_DIR")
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

async fn temporary_directory(name: &str, with_stubs: bool) -> std::io::Result<TemporaryDirectory> {
    use std::os::unix::fs::PermissionsExt;
    let parent = tokio::fs::canonicalize(std::env::temp_dir()).await?;
    let path = parent.join(name);
    tokio::fs::DirBuilder::new()
        .mode(0o700)
        .create(&path)
        .await?;
    let stubs = if with_stubs {
        let dir = parent.join(format!("dim-stubs-{}", uuid::Uuid::new_v4().simple()));
        tokio::fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .await?;
        let stub_dir = dir.join("d");
        tokio::fs::DirBuilder::new()
            .mode(0o000)
            .create(&stub_dir)
            .await?;
        let stub_file = dir.join("f");
        tokio::fs::write(&stub_file, b"").await?;
        tokio::fs::set_permissions(&stub_file, std::fs::Permissions::from_mode(0o000)).await?;
        Some(dir)
    } else {
        None
    };
    Ok(TemporaryDirectory { path, stubs })
}

#[cfg(target_os = "macos")]
struct SeatbeltProfile {
    profile: String,
    args: Vec<OsString>,
    network: bool,
}

#[cfg(target_os = "macos")]
impl SeatbeltProfile {
    fn allow(
        &mut self,
        prefix: &str,
        index: usize,
        entry: &(PathBuf, PathBuf),
        write: bool,
        filter: &str,
    ) {
        let (destination, source) = entry;
        for (alias, path) in std::iter::once(source)
            .chain((destination != source).then_some(destination))
            .enumerate()
        {
            let name = format!("{prefix}_{index}_{alias}");
            let mut parameter = OsString::from(format!("{name}="));
            parameter.push(path);
            self.args.extend(["-D".into(), parameter]);
            self.profile.push_str(&format!(
                "(allow file-read-metadata (path-ancestors (param \"{name}\")))\
                 (allow file-read* {}({filter} (param \"{name}\")))",
                if write { "file-write* file-link " } else { "" }
            ));
            if self.network && filter == "subpath" {
                self.profile.push_str(&format!(
                    "(allow network-outbound (remote unix-socket (subpath (param \"{name}\"))))"
                ));
                if write {
                    self.profile.push_str(&format!(
                        "(allow network-bind network-inbound (local unix-socket (subpath (param \"{name}\"))))"
                    ));
                }
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn prepare_model_a(
    _host: &HostPlatform,
    mut spec: ProcessSpec,
    sensitive: &SensitiveDenylist,
    mounts: &ModelAMounts,
    network: bool,
    _stubs: Option<&Path>,
) -> Result<ProcessSpec, ProcessSpecError> {
    let mut builder = SeatbeltProfile {
        profile: String::from(
            "(version 1)(deny default)(allow process*)(allow sysctl-read)\
             (allow signal (target same-sandbox))\
             (allow ipc-posix-sem)(allow ipc-posix-shm)\
             (allow pseudo-tty)\
             (allow sysctl-write \
             (sysctl-name \"kern.grade_cputype\") \
             (sysctl-name \"kern.tcsm_enable\") \
             (sysctl-name \"kern.wq_limit_cooperative_threads\"))\
             (allow mach-lookup \
             (global-name \"com.apple.system.opendirectoryd.libinfo\"))\
             (allow file-read*)\
             (allow file-write* (literal \"/dev/null\"))\
             (allow file-write-data \
             (literal \"/dev/zero\") \
             (literal \"/dev/tty\") \
             (literal \"/dev/stdout\") \
             (literal \"/dev/stderr\") \
             (literal \"/dev/dtracehelper\") \
             (subpath \"/dev/fd\"))\
             (allow file-ioctl (literal \"/dev/dtracehelper\"))\
             (allow file-read* file-write* file-ioctl (literal \"/dev/ptmx\"))\
             (allow file-read* file-write* file-ioctl \
             (require-all (regex #\"^/dev/ttys[0-9]+$\") \
             (extension \"com.apple.sandbox.pty\")))\
             (allow file-write* file-link (subpath \"/private/tmp\"))",
        ),
        args: Vec::new(),
        network,
    };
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
        builder.profile.push_str(&format!(
            "(allow file-ioctl (require-all (regex #\"^/dev/(ttys[0-9]+|tty)$\") (ioctl-command {command})))"
        ));
    }
    for (index, (entry, filter)) in mounts
        .outer_writable_dirs
        .iter()
        .map(|root| (root, "subpath"))
        .chain(
            mounts
                .outer_writable_files
                .iter()
                .map(|file| (file, "literal")),
        )
        .enumerate()
    {
        builder.allow("ROOT_OUTER", index, entry, true, filter);
    }
    for (index, (path, filter)) in sensitive
        .dirs
        .iter()
        .map(|path| (path, "subpath"))
        .chain(sensitive.files.iter().map(|path| (path, "literal")))
        .enumerate()
    {
        let name = format!("DENY_{index}");
        let mut parameter = OsString::from(format!("{name}="));
        parameter.push(path);
        builder.args.extend(["-D".into(), parameter]);
        builder.profile.push_str(&format!(
            "(deny file-read* file-write* file-link ({filter} (param \"{name}\")))"
        ));
    }
    for (index, (entry, write, filter)) in mounts
        .inner_read_only_dirs
        .iter()
        .map(|root| (root, false, "subpath"))
        .chain(
            mounts
                .inner_read_only_files
                .iter()
                .map(|file| (file, false, "literal")),
        )
        .chain(
            mounts
                .inner_writable_dirs
                .iter()
                .map(|root| (root, true, "subpath")),
        )
        .chain(
            mounts
                .inner_writable_files
                .iter()
                .map(|file| (file, true, "literal")),
        )
        .enumerate()
    {
        builder.allow("ROOT_INNER", index, entry, write, filter);
    }
    let mut deny_ancestors = std::collections::BTreeSet::new();
    for path in sensitive.dirs.iter().chain(&sensitive.files) {
        let mut current = path.parent();
        while let Some(ancestor) = current {
            if ancestor == Path::new("/") {
                break;
            }
            deny_ancestors.insert(ancestor);
            current = ancestor.parent();
        }
    }
    for (index, ancestor) in deny_ancestors.into_iter().enumerate() {
        let name = format!("DENY_ANCESTOR_{index}");
        let mut parameter = OsString::from(format!("{name}="));
        parameter.push(ancestor);
        builder.args.extend(["-D".into(), parameter]);
        builder.profile.push_str(&format!(
            "(deny file-write-unlink (literal (param \"{name}\")))"
        ));
    }
    builder
        .profile
        .push_str("(deny system-fcntl (fcntl-command 80 110))");
    if network {
        builder.profile.push_str(
            "(allow network* (local ip) (remote ip))\
             (allow file-read-metadata (literal \"/var\"))\
             (allow network-outbound (literal \"/private/var/run/mDNSResponder\"))\
             (allow user-preference-read)\
             (allow mach-lookup)\
             (deny mach-lookup \
             (global-name \"com.apple.SecurityServer\") \
             (global-name-regex #\"^com\\.apple\\.securityd\") \
             (global-name-regex #\"^com\\.apple\\.(pasteboard|pboard)\") \
             (global-name-regex #\"^com\\.apple\\.(siri|shortcuts)\") \
             (global-name \"com.apple.bsd.dirhelper\") \
             (global-name \"com.apple.system.opendirectoryd.membership\"))",
        );
    }
    builder.args.extend([
        "-p".into(),
        builder.profile.into(),
        spec.executable.into_os_string(),
    ]);
    builder.args.append(&mut spec.args);
    spec.executable = "/usr/bin/sandbox-exec".into();
    spec.args = builder.args;
    Ok(spec)
}

#[cfg(not(target_os = "macos"))]
fn prepare_model_a(
    host: &HostPlatform,
    mut spec: ProcessSpec,
    sensitive: &SensitiveDenylist,
    mounts: &ModelAMounts,
    network: bool,
    stubs: Option<&Path>,
) -> Result<ProcessSpec, ProcessSpecError> {
    let executable = bubblewrap(&host.env).ok_or_else(|| ProcessSpecError {
        code: "isolation_unavailable",
        reason: BWRAP_UNAVAILABLE.into(),
    })?;
    let stubs = stubs.ok_or_else(|| ProcessSpecError {
        code: "isolation_unavailable",
        reason: "Isolated mask stubs unavailable".into(),
    })?;
    let stub_dir = stubs.join("d");
    let stub_file = stubs.join("f");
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
    args.extend([
        "--ro-bind".into(),
        "/".into(),
        "/".into(),
        "--proc".into(),
        "/proc".into(),
        "--dev".into(),
        "/dev".into(),
        "--tmpfs".into(),
        "/tmp".into(),
    ]);

    args.extend(binds(&[], &[], &mounts.outer_writable_dirs));
    for (destination, source) in &mounts.outer_writable_files {
        args.extend([
            "--bind".into(),
            source.as_os_str().into(),
            destination.as_os_str().into(),
        ]);
    }

    let exempted: Vec<&Path> = mounts
        .inner_read_only_dirs
        .iter()
        .chain(&mounts.inner_read_only_files)
        .chain(&mounts.inner_writable_dirs)
        .chain(&mounts.inner_writable_files)
        .flat_map(|(dest, src)| [dest.as_path(), src.as_path()])
        .collect();

    let mut remount_ro_ancestors = Vec::new();
    for dir in &sensitive.dirs {
        let Ok(meta) = std::fs::metadata(dir) else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        if exempted.contains(&dir.as_path()) {
            continue;
        }
        let has_descendant = exempted
            .iter()
            .any(|path| *path != dir.as_path() && path.starts_with(dir));
        if has_descendant {
            args.extend(["--tmpfs".into(), dir.as_os_str().into()]);
            remount_ro_ancestors.push(dir.clone());
        } else {
            args.extend([
                "--ro-bind".into(),
                stub_dir.as_os_str().into(),
                dir.as_os_str().into(),
            ]);
        }
    }
    for file in &sensitive.files {
        let Ok(meta) = std::fs::metadata(file) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        if exempted.contains(&file.as_path()) {
            continue;
        }
        args.extend([
            "--ro-bind".into(),
            stub_file.as_os_str().into(),
            file.as_os_str().into(),
        ]);
    }

    args.extend(binds(
        &mounts.inner_read_only_dirs,
        &mounts.inner_read_only_files,
        &mounts.inner_writable_dirs,
    ));
    for (destination, source) in &mounts.inner_writable_files {
        args.extend([
            "--bind".into(),
            source.as_os_str().into(),
            destination.as_os_str().into(),
        ]);
    }
    for ancestor in remount_ro_ancestors {
        args.extend(["--remount-ro".into(), ancestor.into_os_string()]);
    }
    args.extend([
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
