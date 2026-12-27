use super::{HostPlatform, SandboxGrant};
use dim_agent_types::grant::{GrantKind, GrantMode};
use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
};

const SHARED_SENSITIVE_HOME_DIRS: &[&[&str]] = &[
    &[".ssh"],
    &[".aws"],
    &[".gnupg"],
    &[".kube"],
    &[".azure"],
    &[".terraform.d"],
    &[".config", "gh"],
    &[".config", "gcloud"],
];

const SHARED_SENSITIVE_HOME_FILES: &[&[&str]] = &[
    &[".netrc"],
    &[".git-credentials"],
    &[".npmrc"],
    &[".cargo", "credentials.toml"],
    &[".cargo", "credentials"],
    &[".pypirc"],
    &[".docker", "config.json"],
    &[".terraformrc"],
];

#[cfg(target_os = "macos")]
const MACOS_APP_SUPPORT_SENSITIVE_DIRS: &[&[&str]] = &[
    &["Google", "Chrome"],
    &["Chromium"],
    &["BraveSoftware"],
    &["Arc"],
    &["Firefox"],
];

#[cfg(all(not(target_os = "macos"), not(windows)))]
const LINUX_CONFIG_BROWSER_DIRS: &[&str] = &["google-chrome", "chromium", "BraveSoftware"];

#[cfg(windows)]
const WINDOWS_LOCAL_APPDATA_DIRS: &[&[&str]] = &[
    &["Google", "Chrome", "User Data"],
    &["Microsoft", "Edge", "User Data"],
    &["BraveSoftware", "Brave-Browser", "User Data"],
    &["Chromium", "User Data"],
    &["Vivaldi", "User Data"],
];

#[cfg(windows)]
const WINDOWS_ROAMING_APPDATA_DIRS: &[&[&str]] = &[
    &["Mozilla", "Firefox"],
    &["Opera Software"],
    &["GitHub CLI"],
    &["gcloud"],
];

fn join_segments(base: &Path, segments: &[&str]) -> PathBuf {
    segments
        .iter()
        .fold(base.to_path_buf(), |path, segment| path.join(segment))
}

#[cfg(any(windows, test))]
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

#[cfg(any(windows, test))]
pub(crate) fn normalize_path_key(path: &Path) -> String {
    let stripped = strip_verbatim_prefix(path);
    let mut normalized = stripped.to_string_lossy().replace('/', "\\");
    while normalized.len() > 3 && normalized.ends_with('\\') {
        normalized.pop();
    }
    normalized.to_ascii_lowercase()
}

#[cfg(any(windows, test))]
fn path_key_starts_with(path: &str, prefix: &str) -> bool {
    if path == prefix {
        return true;
    }
    let Some(rest) = path.strip_prefix(prefix) else {
        return false;
    };
    prefix.ends_with('\\') || rest.starts_with('\\')
}

fn normalize_policy_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        strip_verbatim_prefix(path)
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

fn path_eq(left: &Path, right: &Path) -> bool {
    #[cfg(windows)]
    {
        normalize_path_key(left) == normalize_path_key(right)
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

fn path_starts_with(path: &Path, prefix: &Path) -> bool {
    #[cfg(windows)]
    {
        path_key_starts_with(&normalize_path_key(path), &normalize_path_key(prefix))
    }
    #[cfg(not(windows))]
    {
        path.starts_with(prefix)
    }
}

pub(super) fn push_unique(list: &mut Vec<(PathBuf, PathBuf)>, entry: (PathBuf, PathBuf)) {
    if !list.contains(&entry) {
        list.push(entry);
    }
}

pub(super) fn toolchain_roots(platform: &HostPlatform) -> Vec<PathBuf> {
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
pub(super) struct ResolvedGrants {
    pub(super) read_dirs: Vec<(PathBuf, PathBuf)>,
    pub(super) read_files: Vec<(PathBuf, PathBuf)>,
    pub(super) write_dirs: Vec<(PathBuf, PathBuf)>,
    pub(super) write_files: Vec<(PathBuf, PathBuf)>,
}

pub(super) async fn resolve_sandbox_grants(
    platform: &HostPlatform,
    grants: &[SandboxGrant],
    allow_missing: bool,
) -> ResolvedGrants {
    let session_temp_roots = super::temp_scope::session_temp_root_paths();
    let is_session_temp = |candidate: &Path| {
        session_temp_roots
            .iter()
            .any(|root| path_starts_with(candidate, root))
    };
    let mut resolved = ResolvedGrants::default();
    for grant in grants {
        let path = PathBuf::from(&grant.path);
        if !path.is_absolute() {
            continue;
        }
        if is_session_temp(&path) {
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
        if is_session_temp(&canonical) {
            continue;
        }
        if grant.mode == GrantMode::Write
            && super::is_platform_protected_product_home_grant_write(platform, &canonical)
        {
            continue;
        }
        let entry = (
            normalize_policy_path(&path),
            normalize_policy_path(&canonical),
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

pub(super) struct SensitiveDenylist {
    pub(super) dirs: Vec<PathBuf>,
    pub(super) files: Vec<PathBuf>,
}

impl SensitiveDenylist {
    fn contains_dir(&self, dest: &Path, src: &Path) -> bool {
        self.dirs
            .iter()
            .any(|dir| path_starts_with(dest, dir) || path_starts_with(src, dir))
    }

    fn contains_file(&self, dest: &Path, src: &Path) -> bool {
        self.contains_dir(dest, src)
            || self
                .files
                .iter()
                .any(|file| path_eq(dest, file) || path_eq(src, file))
    }
}

fn collect_candidate_homes(platform: &HostPlatform, env: &[(OsString, OsString)]) -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let mut homes: Vec<PathBuf> = Vec::new();
        let mut push_home = |path: PathBuf| {
            if path.is_absolute() && !homes.iter().any(|existing| path_eq(existing, &path)) {
                homes.push(path);
            }
        };
        for key in ["USERPROFILE", "HOME"] {
            if let Some(value) = super::env_var(env, key).filter(|value| !value.is_empty()) {
                push_home(PathBuf::from(value));
            }
        }
        push_home(platform.home.clone());
        if let Some(process_home) = platform.process_home() {
            push_home(process_home.to_path_buf());
        }
        homes
    }
    #[cfg(not(windows))]
    {
        let home = super::env_var(env, "HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| platform.home.clone());
        let mut homes = vec![home];
        if let Some(process_home) = platform.process_home()
            && process_home.is_absolute()
            && !homes.iter().any(|existing| path_eq(existing, process_home))
        {
            homes.push(process_home.to_path_buf());
        }
        homes
    }
}

fn extend_os_sensitive_dirs_for_home(home: &Path, candidate_dirs: &mut Vec<PathBuf>) {
    #[cfg(target_os = "macos")]
    {
        let app_support = home.join("Library").join("Application Support");
        candidate_dirs.push(home.join("Library").join("Keychains"));
        candidate_dirs.push(home.join("Library").join("Safari"));
        for segments in MACOS_APP_SUPPORT_SENSITIVE_DIRS {
            candidate_dirs.push(join_segments(&app_support, segments));
        }
    }
    #[cfg(all(not(target_os = "macos"), not(windows)))]
    {
        candidate_dirs.push(home.join(".local").join("share").join("keyrings"));
        candidate_dirs.push(home.join(".mozilla").join("firefox"));
        for rel in LINUX_CONFIG_BROWSER_DIRS {
            candidate_dirs.push(home.join(".config").join(rel));
        }
    }
    #[cfg(windows)]
    {
        let local_app_data = home.join("AppData").join("Local");
        let roaming_app_data = home.join("AppData").join("Roaming");
        for segments in WINDOWS_LOCAL_APPDATA_DIRS {
            candidate_dirs.push(join_segments(&local_app_data, segments));
        }
        for segments in WINDOWS_ROAMING_APPDATA_DIRS {
            candidate_dirs.push(join_segments(&roaming_app_data, segments));
        }
    }
}

pub(super) async fn compact_sensitive_denylist(
    platform: &HostPlatform,
    env: &[(OsString, OsString)],
    workspaces: &[(PathBuf, PathBuf)],
    product_homes: &[PathBuf],
) -> SensitiveDenylist {
    let homes = collect_candidate_homes(platform, env);
    let mut candidate_dirs: Vec<PathBuf> = product_homes.to_vec();
    let mut candidate_files = Vec::new();
    let session_temp_roots = super::temp_scope::session_temp_root_paths();
    for root in &session_temp_roots {
        #[cfg(all(unix, not(target_os = "macos")))]
        if root.starts_with(Path::new("/tmp")) {
            continue;
        }
        candidate_dirs.push(root.clone());
        if let Some(lock_path) = super::temp_scope::root_lock_path(root) {
            candidate_files.push(lock_path);
        }
    }

    let xdg_config = super::env_var(env, "XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute());
    if let Some(xdg_config) = &xdg_config {
        candidate_dirs.push(xdg_config.join("gh"));
        candidate_dirs.push(xdg_config.join("gcloud"));
    }

    for home in &homes {
        for segments in SHARED_SENSITIVE_HOME_DIRS {
            candidate_dirs.push(join_segments(home, segments));
        }
        extend_os_sensitive_dirs_for_home(home, &mut candidate_dirs);
        for segments in SHARED_SENSITIVE_HOME_FILES {
            candidate_files.push(join_segments(home, segments));
        }
    }

    #[cfg(all(not(target_os = "macos"), not(windows)))]
    if let Some(xdg_config) = &xdg_config {
        for rel in LINUX_CONFIG_BROWSER_DIRS {
            candidate_dirs.push(xdg_config.join(rel));
        }
    }

    #[cfg(windows)]
    {
        if let Some(local) = super::env_var(env, "LOCALAPPDATA")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
        {
            for segments in WINDOWS_LOCAL_APPDATA_DIRS {
                candidate_dirs.push(join_segments(&local, segments));
            }
        }
        if let Some(roaming) = super::env_var(env, "APPDATA")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
        {
            for segments in WINDOWS_ROAMING_APPDATA_DIRS {
                candidate_dirs.push(join_segments(&roaming, segments));
            }
        }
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
            .any(|(dest, src)| path_eq(dest, candidate) || path_eq(src, candidate))
    };
    let is_product_home =
        |candidate: &Path| product_homes.iter().any(|home| path_eq(home, candidate));
    let is_session_temp_root = |candidate: &Path| {
        session_temp_roots
            .iter()
            .any(|root| path_eq(root, candidate))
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
            .map(|resolved| normalize_policy_path(&resolved));
        for target in std::iter::once(normalize_policy_path(&path)).chain(canonical) {
            if !is_product_home(&target)
                && !is_session_temp_root(&target)
                && is_workspace_exact(&target)
            {
                continue;
            }
            if !dirs.iter().any(|existing| path_eq(existing, &target)) {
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
            .map(|resolved| normalize_policy_path(&resolved));
        for target in std::iter::once(normalize_policy_path(&path)).chain(canonical) {
            if !files.iter().any(|existing| path_eq(existing, &target)) {
                files.push(target);
            }
        }
    }

    SensitiveDenylist { dirs, files }
}

#[derive(Default)]
pub(super) struct ModelAMounts {
    pub(super) outer_writable_dirs: Vec<(PathBuf, PathBuf)>,
    pub(super) outer_writable_files: Vec<(PathBuf, PathBuf)>,
    pub(super) inner_read_only_dirs: Vec<(PathBuf, PathBuf)>,
    pub(super) inner_read_only_files: Vec<(PathBuf, PathBuf)>,
    pub(super) inner_writable_dirs: Vec<(PathBuf, PathBuf)>,
    pub(super) inner_writable_files: Vec<(PathBuf, PathBuf)>,
}

pub(super) struct ModelAPartitionInputs {
    pub(super) workspace_dirs: Vec<(PathBuf, PathBuf)>,
    pub(super) output_dirs: Vec<(PathBuf, PathBuf)>,
    pub(super) temp_entry: (PathBuf, PathBuf),
    pub(super) toolchain_dirs: Vec<(PathBuf, PathBuf)>,
    pub(super) resolved_grants: ResolvedGrants,
}

pub(super) fn partition_model_a_mounts(
    platform: &HostPlatform,
    product_homes: &[PathBuf],
    sensitive: &SensitiveDenylist,
    inputs: ModelAPartitionInputs,
) -> ModelAMounts {
    let is_inside_product_home = |dest: &Path, src: &Path| {
        product_homes
            .iter()
            .any(|home| path_starts_with(dest, home) || path_starts_with(src, home))
    };
    let is_strict_child_of_product_home = |dest: &Path, src: &Path| {
        product_homes.iter().any(|home| {
            (path_starts_with(dest, home) && !path_eq(dest, home))
                || (path_starts_with(src, home) && !path_eq(src, home))
        })
    };

    let mut mounts = ModelAMounts::default();
    for (dest, src) in inputs.workspace_dirs {
        if is_inside_product_home(&dest, &src) {
            if super::is_managed_worktree_path(platform, &src)
                || super::is_managed_worktree_path(platform, &dest)
            {
                push_unique(&mut mounts.inner_writable_dirs, (dest, src));
            }
        } else if sensitive.contains_dir(&dest, &src) {
            push_unique(&mut mounts.inner_writable_dirs, (dest, src));
        } else {
            push_unique(&mut mounts.outer_writable_dirs, (dest, src));
        }
    }
    for (dest, src) in inputs.output_dirs {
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
    let temp_entry = inputs.temp_entry;
    if sensitive.contains_dir(&temp_entry.0, &temp_entry.1) {
        push_unique(&mut mounts.inner_writable_dirs, temp_entry);
    } else {
        push_unique(&mut mounts.outer_writable_dirs, temp_entry);
    }
    for entry in inputs.toolchain_dirs {
        push_unique(&mut mounts.inner_read_only_dirs, entry);
    }
    for entry in inputs.resolved_grants.read_dirs {
        push_unique(&mut mounts.inner_read_only_dirs, entry);
    }
    for entry in inputs.resolved_grants.read_files {
        push_unique(&mut mounts.inner_read_only_files, entry);
    }
    for (dest, src) in inputs.resolved_grants.write_dirs {
        if sensitive.contains_dir(&dest, &src) {
            push_unique(&mut mounts.inner_writable_dirs, (dest, src));
        } else {
            push_unique(&mut mounts.outer_writable_dirs, (dest, src));
        }
    }
    for (dest, src) in inputs.resolved_grants.write_files {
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
    mounts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_platform::ShellStatus;

    struct TempDirGuard(PathBuf);

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp_test_dir(tag: &str) -> TempDirGuard {
        let base =
            normalize_policy_path(&std::fs::canonicalize(std::env::temp_dir()).unwrap()).join(
                format!("dim-sandbox-policy-{tag}-{}", uuid::Uuid::new_v4().simple()),
            );
        std::fs::create_dir_all(&base).unwrap();
        TempDirGuard(base)
    }

    fn test_platform(home: &Path, product_home: &Path) -> HostPlatform {
        let mut platform = HostPlatform::current(ShellStatus::Unavailable {
            code: "test",
            reason: String::new(),
        })
        .unwrap();
        platform.home = home.to_path_buf();
        platform.product_home = Some(product_home.to_path_buf());
        platform.env = vec![
            (OsString::from("HOME"), home.as_os_str().to_os_string()),
            (
                OsString::from("DIMCODE_HOME"),
                product_home.as_os_str().to_os_string(),
            ),
        ];
        platform
    }

    #[test]
    fn windows_path_helpers_strip_verbatim_and_match_case_insensitively() {
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\C:\Work\dir")),
            PathBuf::from(r"C:\Work\dir")
        );
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\UNC\server\share\dir")),
            PathBuf::from(r"\\server\share\dir")
        );
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"C:\Work\dir")),
            PathBuf::from(r"C:\Work\dir")
        );

        assert_eq!(
            normalize_path_key(Path::new(r"\\?\C:/Work/Dir/")),
            r"c:\work\dir"
        );
        assert_eq!(normalize_path_key(Path::new(r"C:\")), r"c:\");

        assert!(path_key_starts_with(r"c:\work\sub", r"c:\work"));
        assert!(path_key_starts_with(r"c:\work", r"c:\work"));
        assert!(path_key_starts_with(r"c:\work", r"c:\"));
        assert!(!path_key_starts_with(r"c:\work2", r"c:\work"));
    }

    #[tokio::test]
    async fn compact_sensitive_denylist_keeps_credentials_and_exempts_workspace() {
        let root = temp_test_dir("denylist");
        let home = root.0.join("home");
        let product_home = root.0.join("product-home");
        let xdg_config = root.0.join("xdg");
        let docker_config = root.0.join("docker");
        let ssh_dir = home.join(".ssh");
        std::fs::create_dir_all(&ssh_dir).unwrap();
        std::fs::create_dir_all(&product_home).unwrap();
        std::fs::create_dir_all(&xdg_config).unwrap();
        std::fs::create_dir_all(&docker_config).unwrap();

        let platform = test_platform(&home, &product_home);
        let env = vec![
            (OsString::from("HOME"), home.as_os_str().to_os_string()),
            (
                OsString::from("USERPROFILE"),
                home.as_os_str().to_os_string(),
            ),
            (
                OsString::from("XDG_CONFIG_HOME"),
                xdg_config.as_os_str().to_os_string(),
            ),
            (
                OsString::from("DOCKER_CONFIG"),
                docker_config.as_os_str().to_os_string(),
            ),
        ];
        let product_homes = vec![normalize_policy_path(&product_home)];
        let workspaces = vec![
            (
                normalize_policy_path(&ssh_dir),
                normalize_policy_path(&ssh_dir),
            ),
            (
                normalize_policy_path(&product_home),
                normalize_policy_path(&product_home),
            ),
        ];

        let denylist =
            compact_sensitive_denylist(&platform, &env, &workspaces, &product_homes).await;

        assert!(
            !denylist.dirs.iter().any(|dir| path_eq(dir, &ssh_dir)),
            "exact non-product workspace should be exempted from denylist"
        );
        assert!(
            denylist.dirs.iter().any(|dir| path_eq(dir, &product_home)),
            "product home must remain denied even when passed as a workspace"
        );
        assert!(
            denylist
                .dirs
                .iter()
                .any(|dir| path_eq(dir, &home.join(".aws")))
        );
        assert!(
            denylist
                .dirs
                .iter()
                .any(|dir| path_eq(dir, &xdg_config.join("gh")))
        );
        assert!(
            denylist
                .dirs
                .iter()
                .any(|dir| path_eq(dir, &xdg_config.join("gcloud")))
        );
        assert!(
            denylist
                .files
                .iter()
                .any(|file| path_eq(file, &home.join(".netrc")))
        );
        assert!(
            denylist
                .files
                .iter()
                .any(|file| path_eq(file, &home.join(".cargo").join("credentials.toml")))
        );
        assert!(
            denylist
                .files
                .iter()
                .any(|file| path_eq(file, &docker_config.join("config.json")))
        );
    }

    #[tokio::test]
    async fn resolve_sandbox_grants_enforces_allow_missing_and_protected_product_home() {
        let root = temp_test_dir("grants");
        let home = root.0.join("home");
        let product_home = root.0.join("product-home");
        let existing_dir = root.0.join("existing-dir");
        let existing_file = root.0.join("existing.txt");
        let missing_dir = root.0.join("missing-dir");
        let missing_file = root.0.join("missing.txt");
        let product_file = product_home.join("config.toml");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&product_home).unwrap();
        std::fs::create_dir_all(&existing_dir).unwrap();
        std::fs::write(&existing_file, "ok").unwrap();
        std::fs::write(&product_file, "secret").unwrap();

        let platform = test_platform(&home, &product_home);
        let grants = vec![
            SandboxGrant {
                path: existing_dir.to_string_lossy().into_owned(),
                kind: GrantKind::Dir,
                mode: GrantMode::Read,
            },
            SandboxGrant {
                path: existing_file.to_string_lossy().into_owned(),
                kind: GrantKind::File,
                mode: GrantMode::Write,
            },
            SandboxGrant {
                path: missing_dir.to_string_lossy().into_owned(),
                kind: GrantKind::Dir,
                mode: GrantMode::Write,
            },
            SandboxGrant {
                path: missing_file.to_string_lossy().into_owned(),
                kind: GrantKind::File,
                mode: GrantMode::Read,
            },
            SandboxGrant {
                path: product_file.to_string_lossy().into_owned(),
                kind: GrantKind::File,
                mode: GrantMode::Write,
            },
            SandboxGrant {
                path: product_file.to_string_lossy().into_owned(),
                kind: GrantKind::File,
                mode: GrantMode::Read,
            },
        ];

        let strict_existing = resolve_sandbox_grants(&platform, &grants, false).await;
        assert_eq!(strict_existing.read_dirs.len(), 1);
        assert_eq!(strict_existing.write_files.len(), 1);
        assert!(strict_existing.write_dirs.is_empty());
        assert_eq!(strict_existing.read_files.len(), 1);
        assert!(path_eq(&strict_existing.read_files[0].0, &product_file));

        let with_missing = resolve_sandbox_grants(&platform, &grants, true).await;
        assert_eq!(with_missing.read_dirs.len(), 1);
        assert_eq!(with_missing.write_dirs.len(), 1);
        assert!(path_eq(&with_missing.write_dirs[0].0, &missing_dir));
        assert_eq!(with_missing.write_files.len(), 1);
        assert!(path_eq(&with_missing.write_files[0].0, &existing_file));
        assert_eq!(with_missing.read_files.len(), 2);
    }

    #[test]
    fn partition_model_a_mounts_separates_product_home_sensitive_and_outer_targets() {
        let root = temp_test_dir("partition");
        let home = root.0.join("home");
        let product_home = root.0.join("product-home");
        let worktree = product_home.join("worktrees").join("wt-1");
        let product_output = product_home.join("outputs").join("run-1");
        let regular_workspace = root.0.join("workspace");
        let sensitive_dir = home.join(".aws");
        let sensitive_sub = sensitive_dir.join("profiles");
        let sensitive_file = home.join(".netrc");
        let outer_file = root.0.join("notes.txt");
        let toolchain_dir = root.0.join("toolchain");
        let temp_dir = root.0.join("tmp");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::create_dir_all(&product_output).unwrap();
        std::fs::create_dir_all(&regular_workspace).unwrap();

        let platform = test_platform(&home, &product_home);
        let product_homes = vec![normalize_policy_path(&product_home)];
        let sensitive = SensitiveDenylist {
            dirs: vec![
                normalize_policy_path(&product_home),
                normalize_policy_path(&sensitive_dir),
            ],
            files: vec![normalize_policy_path(&sensitive_file)],
        };

        let mounts = partition_model_a_mounts(
            &platform,
            &product_homes,
            &sensitive,
            ModelAPartitionInputs {
                workspace_dirs: vec![
                    (regular_workspace.clone(), regular_workspace.clone()),
                    (product_home.clone(), product_home.clone()),
                    (worktree.clone(), worktree.clone()),
                ],
                output_dirs: vec![
                    (product_home.clone(), product_home.clone()),
                    (product_output.clone(), product_output.clone()),
                ],
                temp_entry: (temp_dir.clone(), temp_dir.clone()),
                toolchain_dirs: vec![(toolchain_dir.clone(), toolchain_dir.clone())],
                resolved_grants: ResolvedGrants {
                    read_dirs: Vec::new(),
                    read_files: Vec::new(),
                    write_dirs: vec![(sensitive_sub.clone(), sensitive_sub.clone())],
                    write_files: vec![
                        (sensitive_file.clone(), sensitive_file.clone()),
                        (outer_file.clone(), outer_file.clone()),
                    ],
                },
            },
        );

        assert!(
            mounts
                .outer_writable_dirs
                .iter()
                .any(|(dest, _)| path_eq(dest, &regular_workspace))
        );
        assert!(
            mounts
                .outer_writable_dirs
                .iter()
                .any(|(dest, _)| path_eq(dest, &temp_dir))
        );
        assert!(
            !mounts
                .outer_writable_dirs
                .iter()
                .chain(&mounts.inner_writable_dirs)
                .any(|(dest, _)| path_eq(dest, &product_home))
        );
        assert!(
            mounts
                .inner_writable_dirs
                .iter()
                .any(|(dest, _)| path_eq(dest, &worktree))
        );
        assert!(
            mounts
                .inner_writable_dirs
                .iter()
                .any(|(dest, _)| path_eq(dest, &product_output))
        );
        assert!(
            mounts
                .inner_writable_dirs
                .iter()
                .any(|(dest, _)| path_eq(dest, &sensitive_sub))
        );
        assert_eq!(
            mounts.inner_writable_files,
            vec![(sensitive_file.clone(), sensitive_file)]
        );
        assert_eq!(
            mounts.outer_writable_files,
            vec![(outer_file.clone(), outer_file)]
        );
        assert_eq!(
            mounts.inner_read_only_dirs,
            vec![(toolchain_dir.clone(), toolchain_dir)]
        );
    }
}
