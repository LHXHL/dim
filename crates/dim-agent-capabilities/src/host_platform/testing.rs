use super::*;
use std::path::{Path, PathBuf};

impl Default for HostFacts {
    fn default() -> Self {
        Self {
            home: PathBuf::from("/tmp/dim-home"),
            os: Os::CURRENT,
            arch: "x64".into(),
            timezone: None,
            env: Vec::new(),
            platform_roots: Vec::new(),
            shell: ShellStatus::Unavailable {
                code: "no_shell",
                reason: "no shell in this fixture".into(),
            },
            execution: None,
            toolchain: None,
        }
    }
}

pub fn platform(home: impl Into<PathBuf>) -> HostPlatform {
    platform_with(HostFacts::default().with_home(home))
}

pub fn platform_with(facts: HostFacts) -> HostPlatform {
    HostPlatform::from_facts(facts).expect("the fixture facts name a home")
}

pub fn with_strict_boundary(mut platform: HostPlatform) -> HostPlatform {
    platform.strict_boundary = true;
    platform
}

pub fn with_product_home(mut platform: HostPlatform, home: impl Into<PathBuf>) -> HostPlatform {
    platform.product_home = Some(home.into());
    platform
}

pub fn with_sandbox_backend(mut platform: HostPlatform, backend: SandboxBackend) -> HostPlatform {
    platform.backend_override = Some(backend);
    platform
}

#[cfg(windows)]
pub fn with_windows_write_restricted(platform: HostPlatform) -> HostPlatform {
    let cell = Arc::new(std::sync::OnceLock::new());
    let _ = cell.set(super::windows_sandbox::WindowsBackend::WriteRestricted);
    HostPlatform {
        windows_backend: cell,
        ..platform
    }
}

#[cfg(windows)]
pub fn with_windows_unavailable(platform: HostPlatform, reason: &'static str) -> HostPlatform {
    let cell = Arc::new(std::sync::OnceLock::new());
    let _ = cell.set(super::windows_sandbox::WindowsBackend::Unavailable(reason));
    HostPlatform {
        windows_backend: cell,
        ..platform
    }
}

#[cfg(windows)]
pub fn revoke_write_root_ace(product_home: &Path, root: &Path) -> io::Result<bool> {
    super::windows_sandbox::write_restricted::revoke_write_root_ace(product_home, root)
}

#[cfg(windows)]
pub fn ensure_write_root_ace_raw(path: &Path, sid: &str, is_dir: bool) -> io::Result<bool> {
    let local_sid = super::windows_sandbox::write_restricted::token::LocalSid::from_string(sid)?;
    super::windows_sandbox::write_restricted::acl::ensure_allow_write_ace(
        path,
        local_sid.as_ptr(),
        is_dir,
    )
}

#[cfg(windows)]
pub fn restricted_token_default_dacl_preserves_existing_aces() -> io::Result<()> {
    use super::windows_sandbox::write_restricted::token;
    token::restricted_token_default_dacl_preserves_existing_aces()
}

pub fn current(shell: ShellStatus) -> HostPlatform {
    platform_with(HostFacts::from_process(shell).expect("the process names a home"))
}

pub fn spawn_tree(platform: &HostPlatform, spec: ProcessSpec) -> io::Result<ProcessTree> {
    platform.spawn_tree(spec)
}

pub fn spawn_with_stdin_process(
    platform: &HostPlatform,
    spec: ProcessSpec,
    stdin: Vec<u8>,
) -> io::Result<ProcessTree> {
    platform.spawn_with_stdin_process(spec, stdin)
}

pub async fn build_process_spec(
    platform: &HostPlatform,
    command: &str,
    cwd: &Path,
) -> Result<(ProcessSpec, ExecShellRuntime), ProcessSpecError> {
    platform.build_process_spec(command, cwd).await
}

pub fn spawn_pty(
    platform: &HostPlatform,
    spec: ProcessSpec,
    size: PtySize,
) -> io::Result<PtyProcessTree> {
    platform.spawn_pty(spec, size)
}
