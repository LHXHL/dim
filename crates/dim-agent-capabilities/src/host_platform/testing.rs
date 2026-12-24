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
