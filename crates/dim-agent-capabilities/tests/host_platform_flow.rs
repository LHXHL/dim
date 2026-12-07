//! HostPlatform acceptance on Unix (`docs/architecture/rust-agent/plugins/HostPlatform.md`).
use base64::Engine;
use dim_agent_capabilities::execution_settings::{ExecutionSettings, ExecutionSettingsHost};
use dim_agent_capabilities::host_platform::*;
use dim_agent_capabilities::toolchain::{InstalledToolchain, ToolchainSourceHost};
use rutis::host::CtxHost;
use std::{
    ffi::OsString,
    io::Read,
    os::fd::{AsRawFd, FromRawFd},
    os::unix::ffi::OsStrExt,
    path::PathBuf,
    time::Duration,
};
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;

fn env(pairs: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
    pairs
        .iter()
        .map(|(key, value)| (OsString::from(key), OsString::from(value)))
        .collect()
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only probes the process.
    unsafe { libc::kill(pid, 0) == 0 }
}

/// A FIFO every confined script opens and every descendant inherits: its pid
/// line proves the grandchild was forked, and EOF proves the last writer ended.
/// The read end is nonblocking and every read is bounded, so a writer that
/// never opens or never closes fails the test without an outer timeout.
const FIXTURE_BOUND: Duration = Duration::from_secs(5);
struct Health {
    fifo: PathBuf,
    pid: tokio::sync::oneshot::Receiver<Result<i32, String>>,
    ended: tokio::sync::oneshot::Receiver<Result<(), String>>,
}
impl Health {
    fn start(directory: &std::path::Path) -> Self {
        let fifo = directory.join("alive.fifo");
        let name = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: mkfifo only creates the named node.
        let created = unsafe { libc::mkfifo(name.as_ptr(), 0o600) };
        assert_eq!(
            created,
            0,
            "mkfifo {}: {}",
            fifo.display(),
            std::io::Error::last_os_error()
        );
        let (pid, received) = tokio::sync::oneshot::channel();
        let (done, ended) = tokio::sync::oneshot::channel();
        let reading = fifo.clone();
        tokio::task::spawn_blocking(move || {
            let (mut reader, keep) = match open_channel(&reading) {
                Ok(channel) => channel,
                Err(error) => {
                    let _ = pid.send(Err(error.clone()));
                    let _ = done.send(Err(error));
                    return;
                }
            };
            match read_pid(&mut reader, &reading) {
                Ok(child) => {
                    drop(keep);
                    let _ = pid.send(Ok(child));
                    let _ = done.send(read_eof(&mut reader, &reading));
                }
                Err(error) => {
                    drop(keep);
                    let _ = pid.send(Err(error.clone()));
                    let _ = done.send(Err(error));
                }
            }
        });
        Self {
            fifo,
            pid: received,
            ended,
        }
    }
    fn path(&self) -> &std::path::Path {
        &self.fifo
    }
    /// The grandchild's pid, once the script wrote it.
    async fn spawned(&mut self) -> i32 {
        (&mut self.pid)
            .await
            .expect("the health reader ended")
            .unwrap_or_else(|error| panic!("{error}"))
    }
    /// EOF: every writer of the channel ended.
    async fn ended(self) {
        self.ended
            .await
            .expect("the health reader ended")
            .unwrap_or_else(|error| panic!("{error}"))
    }
}

/// Opens the FIFO's nonblocking read end and a writer that keeps it open until
/// the pid line arrives, so a writerless FIFO cannot look like an early EOF.
fn open_channel(path: &std::path::Path) -> Result<(std::fs::File, std::fs::File), String> {
    let reader = open_fifo(path, libc::O_RDONLY | libc::O_NONBLOCK)?;
    let keep = open_fifo(path, libc::O_WRONLY | libc::O_NONBLOCK)?;
    Ok((reader, keep))
}

fn open_fifo(path: &std::path::Path, flags: libc::c_int) -> Result<std::fs::File, String> {
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: open reads only the path and returns a fresh descriptor.
    let fd = unsafe { libc::open(name.as_ptr(), flags | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(format!(
            "open {}: {}",
            path.display(),
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: fd is a fresh descriptor owned by this file.
    Ok(unsafe { std::fs::File::from_raw_fd(fd) })
}

/// Whether `fd` is readable within `remaining`; poll has no `FD_SETSIZE`
/// limit, while macOS keeps the `select` the confined helper tests rely on.
fn ready_before(fd: std::os::fd::RawFd, remaining: std::time::Duration) -> libc::c_int {
    #[cfg(target_os = "macos")]
    {
        let mut set = unsafe { std::mem::zeroed::<libc::fd_set>() };
        // SAFETY: FD_SET writes into the set and the descriptor is open.
        unsafe { libc::FD_SET(fd, &mut set) };
        let mut timeout = libc::timeval {
            tv_sec: remaining.as_secs() as libc::time_t,
            tv_usec: remaining.subsec_micros() as libc::suseconds_t,
        };
        // SAFETY: select only reads the descriptor set and the timeout.
        unsafe {
            libc::select(
                fd + 1,
                &mut set,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut timeout,
            )
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let mut polled = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let millis = remaining.as_millis().min(i32::MAX as u128) as libc::c_int;
        // SAFETY: poll reads one descriptor entry and does not retain it.
        unsafe { libc::poll(&mut polled, 1, millis) }
    }
}

/// Whether the descriptor is readable before `deadline`.
fn readable(file: &std::fs::File, deadline: std::time::Instant) -> bool {
    loop {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return false;
        }
        let fd = file.as_raw_fd();
        let ready = ready_before(fd, remaining);
        if ready > 0 {
            return true;
        }
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            assert_eq!(
                error.kind(),
                std::io::ErrorKind::Interrupted,
                "wait for the health channel: {error}"
            );
        }
    }
}

fn read_pid(file: &mut std::fs::File, path: &std::path::Path) -> Result<i32, String> {
    let deadline = std::time::Instant::now() + FIXTURE_BOUND;
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        match file.read(&mut byte) {
            Ok(0) => return Err(format!("{} closed before the pid line", path.display())),
            Ok(_) if byte[0] == b'\n' => break,
            Ok(_) => line.push(byte[0]),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if !readable(file, deadline) {
                    return Err(format!(
                        "{} held no pid line within {FIXTURE_BOUND:?}",
                        path.display()
                    ));
                }
            }
            Err(error) => return Err(format!("read {}: {error}", path.display())),
        }
    }
    String::from_utf8(line)
        .map_err(|error| format!("{} held a non-UTF-8 pid: {error}", path.display()))?
        .trim()
        .parse()
        .map_err(|error| format!("{} held no pid: {error}", path.display()))
}

fn read_eof(file: &mut std::fs::File, path: &std::path::Path) -> Result<(), String> {
    let deadline = std::time::Instant::now() + FIXTURE_BOUND;
    let mut buffer = [0u8; 4096];
    loop {
        match file.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if !readable(file, deadline) {
                    return Err(format!(
                        "a process still held {} after {FIXTURE_BOUND:?}",
                        path.display()
                    ));
                }
            }
            Err(error) => return Err(format!("read {}: {error}", path.display())),
        }
    }
}

/// Waits for the pipe's EOF, which arrives only when its last writer ended.
async fn drained(stdout: &mut (impl tokio::io::AsyncRead + Unpin), pid: i32) {
    let started = std::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut rest = Vec::new();
        stdout.read_to_end(&mut rest).await.unwrap();
    })
    .await
    .unwrap_or_else(|_| panic!("{pid} still wrote to stdout after {:?}", started.elapsed()));
}

#[tokio::test]
async fn shell_resolution_follows_the_preference_and_never_fails_the_service() {
    let path = env(&[("PATH", "/usr/bin:/bin"), ("SHELL", "/bin/sh")]);
    let ShellStatus::Available(login) = resolve_shell(Ok(None), &path).await else {
        panic!("a POSIX host has /bin/sh")
    };
    assert_eq!(login.executable_path, PathBuf::from("/bin/sh"));
    assert_eq!(login.edition, ShellEdition::Sh);
    assert_eq!(login.source, ShellSource::Login);
    assert_eq!(login.output_encoding, OutputEncoding::Utf8);

    let explicit = br#"{"version":1,"executablePath":"/bin/sh"}"#.to_vec();
    let ShellStatus::Available(chosen) = resolve_shell(Ok(Some(explicit)), &path).await else {
        panic!("/bin/sh is a candidate")
    };
    assert_eq!(chosen.source, ShellSource::Explicit);

    let missing = br#"{"version":1,"executablePath":"/nonexistent/zsh"}"#.to_vec();
    match resolve_shell(Ok(Some(missing)), &path).await {
        ShellStatus::Unavailable { code, reason } => {
            assert_eq!(code, EXEC_SHELL_UNAVAILABLE);
            assert!(reason.contains("/nonexistent/zsh"), "{reason}");
        }
        other => panic!("an explicit path never falls back: {other:?}"),
    }
    for invalid in [
        &br#"{"version":2}"#[..],
        br#"{"version":1,"shell":"bash"}"#,
        br#"{"version":1,"executablePath":"bin/bash"}"#,
        br#"{"version":1,"executablePath":""}"#,
        br#"{"executablePath":"/bin/sh"}"#,
        b"not json",
    ] {
        assert!(matches!(
            resolve_shell(Ok(Some(invalid.to_vec())), &path).await,
            ShellStatus::Unavailable {
                code: EXEC_SHELL_CONFIG_INVALID,
                ..
            }
        ));
    }
    assert!(matches!(
        resolve_shell(Err("unreadable".into()), &path).await,
        ShellStatus::Unavailable {
            code: EXEC_SHELL_CONFIG_INVALID,
            ..
        }
    ));
}

fn path_string(path: impl AsRef<std::path::Path>) -> String {
    path.as_ref().to_string_lossy().into_owned()
}

#[tokio::test]
async fn spawn_isolates_the_environment_and_terminate_releases_the_tree() {
    let platform = testing::current(ShellStatus::Unavailable {
        code: EXEC_SHELL_UNAVAILABLE,
        reason: "spawn does not need a shell".into(),
    });
    let cwd = std::env::temp_dir();

    let mut tree = testing::spawn_tree(
        &platform,
        ProcessSpec {
            executable: "/bin/sh".into(),
            args: vec!["-c".into(), "env; cat".into()],
            cwd: cwd.clone(),
            env: env(&[("ONLY", "this")]),
        },
    )
    .unwrap();
    let mut output = String::new();
    tree.stdout().read_to_string(&mut output).await.unwrap();
    assert!(tree.wait().await.unwrap().success());
    assert!(output.contains("ONLY=this"), "{output}");
    assert!(!output.contains("HOME="), "{output}");

    let spawn_tree = || {
        testing::spawn_tree(
            &platform,
            ProcessSpec {
                executable: "/bin/sh".into(),
                args: vec!["-c".into(), "sleep 100 & echo $!; wait".into()],
                cwd: cwd.clone(),
                env: vec![],
            },
        )
        .unwrap()
    };
    let grandchild = |tree: &mut ProcessTree| {
        let mut stdout = tree.stdout();
        async move {
            let mut line = Vec::new();
            let mut byte = [0u8];
            while stdout.read(&mut byte).await.unwrap() == 1 && byte[0] != b'\n' {
                line.push(byte[0]);
            }
            (
                String::from_utf8(line).unwrap().parse::<i32>().unwrap(),
                stdout,
            )
        }
    };
    let mut tree = spawn_tree();
    let (pid, mut stdout) = grandchild(&mut tree).await;
    assert!(alive(pid));
    tree.terminate().await.unwrap();
    drained(&mut stdout, pid).await;

    let mut tree = spawn_tree();
    let (pid, mut stdout) = grandchild(&mut tree).await;
    drop(tree);
    drained(&mut stdout, pid).await;

    assert!(
        testing::spawn_tree(
            &platform,
            ProcessSpec {
                executable: "/bin/sh".into(),
                args: vec!["-c".into(), "true".into()],
                cwd: cwd.join("dim-missing-cwd-for-spawn"),
                env: vec![],
            }
        )
        .is_err()
    );
}

#[tokio::test]
async fn unchanged_shell_preferences_reuse_detection_and_edits_recover() {
    const CHILD_HOME: &str = "DIM_TEST_SHELL_CACHE_HOME";
    let Some(home) = std::env::var_os(CHILD_HOME) else {
        let home = std::env::temp_dir().join(format!("dim-shell-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let home = home.canonicalize().unwrap();
        let bin = home.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let shell = bin.join("bash");
        std::os::unix::fs::symlink("/bin/bash", &shell).unwrap();
        std::fs::write(
            home.join("exec-shell.json"),
            serde_json::json!({
                "version": 1, "executablePath": shell,
            })
            .to_string(),
        )
        .unwrap();
        let output = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "host_platform_flow::unchanged_shell_preferences_reuse_detection_and_edits_recover",
                "--nocapture",
            ])
            .env(CHILD_HOME, &home)
            .env("SHELL", &shell)
            .env("PATH", &bin)
            .output()
            .await
            .unwrap();
        std::fs::remove_dir_all(home).unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stdout}\n{stderr}");
        assert!(
            stdout.contains("1 passed;"),
            "child shell-cache probe ran no test:\n{stdout}\n{stderr}"
        );
        return;
    };
    let home = PathBuf::from(home);
    let shell = home.join("bin/bash");
    std::fs::remove_file(&shell).unwrap();
    let root = rutis::Ctx::root_with(tokio::runtime::Handle::current());
    let storage = root
        .plugin(dim_agent_capabilities::file_storage::FileStoragePlugin::new(vec![home.clone()]));
    (&storage).await.unwrap();
    let catalog = dim_agent_capabilities::catalog();
    let build = Default::default();
    let names = dim_agent_runtime::Names::copy(&catalog, &build);
    let _execution = root
        .provide(
            dim_agent_capabilities::execution_settings::ExecutionSettingsHost::fixed(
                Default::default(),
            ),
        )
        .unwrap();
    let _toolchain = root
        .provide(dim_agent_capabilities::toolchain::ToolchainSourceHost::fixed(vec![]))
        .unwrap();
    let platform = root.plugin(
        HostPlatformPlugin::new(
            &names,
            HostPlatformConfig {
                execution: names.key().unwrap(),
                toolchain: names.key().unwrap(),
                exec_shell_file: Some((0, "exec-shell.json".into())),
                home: None,
            },
        )
        .unwrap(),
    );
    (&platform).await.unwrap();
    let platform = root.get::<HostPlatform>().unwrap();
    assert!(matches!(
        platform.exec_shell().await,
        ShellStatus::Unavailable {
            code: EXEC_SHELL_UNAVAILABLE,
            ..
        }
    ));
    std::os::unix::fs::symlink("/bin/bash", &shell).unwrap();
    let selected = platform.exec_shell().await;
    assert!(matches!(selected, ShellStatus::Available(_)));
    std::fs::remove_file(&shell).unwrap();
    let cloned = (*platform).clone();
    for status in futures_util::future::join_all([platform.exec_shell(), cloned.exec_shell()]).await
    {
        assert_eq!(status, selected);
    }
    let config = home.join("exec-shell.json");
    let changed = serde_json::json!({"version":1,"executablePath":shell}).to_string() + "\n";
    std::fs::write(&config, &changed).unwrap();
    assert!(matches!(
        platform.exec_shell().await,
        ShellStatus::Unavailable {
            code: EXEC_SHELL_UNAVAILABLE,
            ..
        }
    ));
    std::os::unix::fs::symlink("/bin/bash", &shell).unwrap();
    assert_eq!(platform.exec_shell().await, selected);
    std::fs::write(&config, "invalid").unwrap();
    assert!(matches!(
        platform.exec_shell().await,
        ShellStatus::Unavailable {
            code: EXEC_SHELL_CONFIG_INVALID,
            ..
        }
    ));
    std::fs::remove_file(&config).unwrap();
    assert!(matches!(
        platform.exec_shell().await,
        ShellStatus::Available(_)
    ));
    root.shutdown().await.unwrap();
}

/// A start whose stdin carries the payload and then closes it.
#[tokio::test]
async fn spawn_with_stdin_delivers_the_bytes_and_closes_the_pipe() {
    let platform = testing::current(ShellStatus::Unavailable {
        code: EXEC_SHELL_UNAVAILABLE,
        reason: "spawn does not need a shell".into(),
    });
    let cwd = std::env::temp_dir();
    let payload = br#"{"hook_event_name":"Stop"}"#.to_vec();
    let mut tree = testing::spawn_with_stdin_process(
        &platform,
        ProcessSpec {
            executable: "/bin/sh".into(),
            args: vec!["-c".into(), "cat; echo done".into()],
            cwd: cwd.clone(),
            env: vec![],
        },
        payload.clone(),
    )
    .unwrap();
    let mut output = String::new();
    tree.stdout().read_to_string(&mut output).await.unwrap();
    assert!(tree.wait().await.unwrap().success());
    assert_eq!(output, "{\"hook_event_name\":\"Stop\"}done\n");

    let mut tree = testing::spawn_with_stdin_process(
        &platform,
        ProcessSpec {
            executable: "/bin/sh".into(),
            args: vec!["-c".into(), "echo ok".into()],
            cwd,
            env: vec![],
        },
        vec![b'x'; 4 * 1024 * 1024],
    )
    .unwrap();
    let mut output = String::new();
    tree.stdout().read_to_string(&mut output).await.unwrap();
    assert!(tree.wait().await.unwrap().success());
    assert_eq!(output, "ok\n");
}

#[cfg(not(target_os = "macos"))]
#[tokio::test]
async fn sandbox_backend_reports_the_bubblewrap_preparation_uses() {
    use std::os::unix::fs::PermissionsExt;
    let base = tokio::fs::canonicalize(std::env::temp_dir())
        .await
        .unwrap()
        .join(format!("dim-backend-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&base).unwrap();
    let mut facts = HostFacts::from_process(ShellStatus::Unavailable {
        code: "test",
        reason: String::new(),
    })
    .unwrap();
    facts.env = env(&[("PATH", base.to_str().unwrap())]);
    let platform = testing::platform_with(facts);
    assert!(matches!(
        platform.sandbox_backend(),
        SandboxBackend::Unavailable { reason } if reason.contains("bubblewrap")
    ));
    let bwrap = base.join("bwrap");
    std::fs::write(&bwrap, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&bwrap, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(platform.sandbox_backend(), SandboxBackend::Available);
    std::fs::remove_dir_all(base).unwrap();
}

/// The host-owned helper is always confined where the platform can confine,
/// whatever the Process isolation switch says.
fn confined_facts(settings: ExecutionSettings) -> HostFacts {
    let mut facts = HostFacts::from_process(ShellStatus::Unavailable {
        code: "test",
        reason: String::new(),
    })
    .unwrap();
    facts.execution = Some(ExecutionSettingsHost::fixed(settings));
    facts
}
fn confined_platform(settings: ExecutionSettings) -> HostPlatform {
    testing::platform_with(confined_facts(settings))
}

/// The user's Process isolation switch, off.
fn switch_off() -> ExecutionSettings {
    ExecutionSettings {
        sandbox: false,
        network: false,
    }
}

fn quote(path: &std::path::Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\\''"))
}

fn unique(name: &str) -> String {
    format!("{name}-{}", uuid::Uuid::new_v4().simple())
}

/// A bash for the `/dev/tcp` loopback probe, which is not a POSIX feature:
/// `/bin/bash`, or `bash` on the captured `PATH`. A host without one skips
/// that probe.
fn bash() -> Option<PathBuf> {
    let bash = PathBuf::from("/bin/bash");
    if bash.is_file() {
        return Some(bash);
    }
    std::env::var_os("PATH").and_then(|entries| {
        std::env::split_paths(&entries)
            .map(|directory| directory.join("bash"))
            .find(|candidate| candidate.is_file())
    })
}

/// A perl for the `setpgrp` probe, from the captured `PATH`. A host without
/// one skips that probe.
fn perl() -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|entries| {
        std::env::split_paths(&entries)
            .map(|directory| directory.join("perl"))
            .find(|candidate| candidate.is_file())
    })
}

async fn confined(
    platform: &HostPlatform,
    script: &str,
    write: &std::path::Path,
    timeout: Duration,
) -> Result<ConfinedOutput, ConfinedError> {
    platform
        .spawn_confined_process(
            ConfinedSpec {
                executable: "/bin/sh".into(),
                args: vec!["-c".into(), script.into()],
                env: vec![],
            },
            Confinement {
                read: vec![],
                write: vec![write.to_owned()],
                timeout,
                stdout_limit: 64 * 1024,
                stderr_limit: 64 * 1024,
                services: SystemServices::None,
            },
            CancellationToken::new(),
        )
        .await
}

#[tokio::test]
async fn a_confined_helper_reads_its_grants_and_writes_only_its_directory() {
    let base = std::env::temp_dir().join(unique("dim-confined"));
    let read = base.join("read");
    let write = base.join("write");
    std::fs::create_dir_all(&read).unwrap();
    std::fs::create_dir_all(&write).unwrap();
    let input = read.join("input.txt");
    std::fs::write(&input, "confined-input").unwrap();
    let platform = confined_platform(switch_off());
    #[cfg(not(target_os = "macos"))]
    if !matches!(platform.sandbox_backend(), SandboxBackend::Available) {
        eprintln!("bubblewrap is not installed; the confined cases need it");
        std::fs::remove_dir_all(&base).unwrap();
        return;
    }

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let temp_escape = std::env::temp_dir().join(unique("dim-confined-escape"));
    let home_escape = unique("dim-confined-escape");
    let script = format!(
        "cat {input} > /dev/null && echo read=yes || echo read=no\n\
         printf '%s' \"$(cat {input})\" > {write}/result.txt && echo write=yes || echo write=no\n\
         echo x > {read}/escape.txt 2>/dev/null && echo read-side=yes || echo read-side=no\n\
         echo x > {temp} 2>/dev/null && echo temp=yes || echo temp=no\n\
         echo x > \"$HOME/{home_escape}\" 2>/dev/null && echo home=yes || echo home=no\n",
        input = quote(&input),
        write = quote(&write),
        read = quote(&read),
        temp = quote(&temp_escape),
    );
    let has_home = std::env::var_os("HOME").is_some();

    let mut control = testing::spawn_tree(
        &platform,
        ProcessSpec {
            executable: "/bin/sh".into(),
            args: vec!["-c".into(), script.clone().into()],
            cwd: write.clone(),
            env: vec![],
        },
    )
    .unwrap();
    let mut control_output = String::new();
    control
        .stdout()
        .read_to_string(&mut control_output)
        .await
        .unwrap();
    assert!(control.wait().await.unwrap().success());
    for probe in ["read=yes", "write=yes", "read-side=yes", "temp=yes"] {
        assert!(
            control_output.contains(probe),
            "the unconfined control did not report {probe}: {control_output}"
        );
    }
    std::fs::remove_file(&temp_escape).unwrap();
    std::fs::remove_file(read.join("escape.txt")).unwrap();

    let output = platform
        .spawn_confined_process(
            ConfinedSpec {
                executable: "/bin/sh".into(),
                args: vec!["-c".into(), script.into()],
                env: vec![],
            },
            Confinement {
                read: vec![input.clone()],
                write: vec![write.clone()],
                timeout: Duration::from_secs(30),
                stdout_limit: 64 * 1024,
                stderr_limit: 64 * 1024,
                services: SystemServices::None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(output.confined, "the helper must report its confinement");
    assert!(
        output.status.success(),
        "{:?}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = String::from_utf8(output.stdout).unwrap();
    for probe in ["read=yes", "write=yes", "read-side=no", "temp=no"] {
        assert!(
            output.contains(probe),
            "the confined helper did not report {probe}: {output}"
        );
    }
    assert!(
        output.contains("home=no") || !has_home,
        "a confined helper must not write into the home: {output}"
    );
    assert_eq!(
        std::fs::read_to_string(write.join("result.txt")).unwrap(),
        "confined-input"
    );
    assert!(!read.join("escape.txt").exists());
    assert!(!temp_escape.exists());

    let Some(bash) = bash() else {
        eprintln!("bash is not installed; the loopback probe is skipped");
        std::fs::remove_dir_all(&base).unwrap();
        return;
    };
    let probe = format!(
        "if exec 3<>/dev/tcp/127.0.0.1/{port} 2>/dev/null; then echo tcp=yes; else echo tcp=no; fi\n"
    );
    let mut control = testing::spawn_tree(
        &platform,
        ProcessSpec {
            executable: bash.clone(),
            args: vec!["-c".into(), probe.clone().into()],
            cwd: write.clone(),
            env: vec![],
        },
    )
    .unwrap();
    let mut control_output = String::new();
    control
        .stdout()
        .read_to_string(&mut control_output)
        .await
        .unwrap();
    assert!(control.wait().await.unwrap().success());
    assert!(
        control_output.contains("tcp=yes"),
        "the unconfined control did not reach the listener: {control_output}"
    );
    let output = platform
        .spawn_confined_process(
            ConfinedSpec {
                executable: bash,
                args: vec!["-c".into(), probe.into()],
                env: vec![],
            },
            Confinement {
                read: vec![],
                write: vec![write.clone()],
                timeout: Duration::from_secs(30),
                stdout_limit: 64 * 1024,
                stderr_limit: 64 * 1024,
                services: SystemServices::None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(output.confined, "the helper must report its confinement");
    assert!(output.status.success());
    let output = String::from_utf8(output.stdout).unwrap();
    assert!(
        output.contains("tcp=no"),
        "a confined helper reached a loopback listener: {output}"
    );
    std::fs::remove_dir_all(&base).unwrap();
}

#[tokio::test]
async fn a_confined_helper_timeout_kills_its_grandchild() {
    let base = std::env::temp_dir().join(unique("dim-confined-timeout"));
    let write = base.join("write");
    std::fs::create_dir_all(&write).unwrap();
    let health = Health::start(&write);
    let script = format!(
        "exec 9>{}\nsleep 100 &\necho $! >&9\nwait\n",
        quote(health.path())
    );
    let platform = confined_platform(switch_off());
    let result = confined(&platform, &script, &write, Duration::from_millis(300)).await;
    assert!(
        matches!(result, Err(ConfinedError::TimedOut)),
        "{:?}",
        result.err()
    );
    health.ended().await;
    std::fs::remove_dir_all(&base).unwrap();
}

#[tokio::test]
async fn a_confined_helper_stdout_cap_kills_the_tree() {
    let base = std::env::temp_dir().join(unique("dim-confined-cap"));
    let write = base.join("write");
    std::fs::create_dir_all(&write).unwrap();
    let health = Health::start(&write);
    let script = format!(
        "exec 9>{}\nsleep 100 &\necho $! >&9\nwhile :; do echo 0123456789abcdef; done\n",
        quote(health.path())
    );
    let platform = confined_platform(switch_off());
    let result = platform
        .spawn_confined_process(
            ConfinedSpec {
                executable: "/bin/sh".into(),
                args: vec!["-c".into(), script.into()],
                env: vec![],
            },
            Confinement {
                read: vec![],
                write: vec![write.clone()],
                timeout: Duration::from_secs(30),
                stdout_limit: 1024,
                stderr_limit: 64 * 1024,
                services: SystemServices::None,
            },
            CancellationToken::new(),
        )
        .await;
    assert!(
        matches!(
            result,
            Err(ConfinedError::OutputLimit {
                stream: ConfinedStream::Stdout
            })
        ),
        "{:?}",
        result.err()
    );
    health.ended().await;
    std::fs::remove_dir_all(&base).unwrap();
}

#[tokio::test]
async fn a_confined_helper_cancel_kills_the_tree() {
    let base = std::env::temp_dir().join(unique("dim-confined-cancel"));
    let write = base.join("write");
    std::fs::create_dir_all(&write).unwrap();
    let mut health = Health::start(&write);
    let script = format!(
        "exec 9>{}\nsleep 100 &\necho $! >&9\nwait\n",
        quote(health.path())
    );
    let platform = confined_platform(switch_off());
    let cancel = CancellationToken::new();
    let (result, cancelled_at) = tokio::join!(
        platform.spawn_confined_process(
            ConfinedSpec {
                executable: "/bin/sh".into(),
                args: vec!["-c".into(), script.into()],
                env: vec![],
            },
            Confinement {
                read: vec![],
                write: vec![write.clone()],
                timeout: Duration::from_secs(30),
                stdout_limit: 64 * 1024,
                stderr_limit: 64 * 1024,
                services: SystemServices::None,
            },
            cancel.clone(),
        ),
        async {
            health.spawned().await;
            let cancelled_at = std::time::Instant::now();
            cancel.cancel();
            cancelled_at
        },
    );
    assert!(
        matches!(result, Err(ConfinedError::Cancelled)),
        "{:?}",
        result.err()
    );
    assert!(
        cancelled_at.elapsed() < Duration::from_secs(10),
        "cancel waited for the helper"
    );
    health.ended().await;
    std::fs::remove_dir_all(&base).unwrap();
}

#[tokio::test]
async fn a_confined_helper_refuses_relative_and_missing_paths() {
    let base = std::env::temp_dir().join(unique("dim-confined-invalid"));
    let write = base.join("write");
    std::fs::create_dir_all(&write).unwrap();
    let file = base.join("file");
    std::fs::write(&file, "x").unwrap();
    let platform = confined_platform(switch_off());
    let missing = base.join("missing");
    let cases = [
        Confinement {
            read: vec![PathBuf::from("relative.txt")],
            write: vec![write.clone()],
            timeout: Duration::from_secs(5),
            stdout_limit: 1024,
            stderr_limit: 1024,
            services: SystemServices::None,
        },
        Confinement {
            read: vec![missing],
            write: vec![write.clone()],
            timeout: Duration::from_secs(5),
            stdout_limit: 1024,
            stderr_limit: 1024,
            services: SystemServices::None,
        },
        Confinement {
            read: vec![],
            write: vec![file],
            timeout: Duration::from_secs(5),
            stdout_limit: 1024,
            stderr_limit: 1024,
            services: SystemServices::None,
        },
    ];
    for confinement in cases {
        let result = platform
            .spawn_confined_process(
                ConfinedSpec {
                    executable: "/bin/sh".into(),
                    args: vec!["-c".into(), "true".into()],
                    env: vec![],
                },
                confinement,
                CancellationToken::new(),
            )
            .await;
        assert!(
            matches!(result, Err(ConfinedError::InvalidPath { .. })),
            "{:?}",
            result.err()
        );
    }
    std::fs::remove_dir_all(&base).unwrap();
}

#[cfg(not(target_os = "macos"))]
#[tokio::test]
async fn a_host_without_bubblewrap_runs_the_confined_helper_unconfined() {
    let base = std::env::temp_dir().join(unique("dim-confined-unconfined"));
    let write = base.join("write");
    let bin = base.join("bin");
    std::fs::create_dir_all(&write).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    let mut facts = confined_facts(switch_off());
    facts.env = env(&[("PATH", bin.to_str().unwrap())]);
    let platform = testing::platform_with(facts);
    let output = platform
        .spawn_confined_process(
            ConfinedSpec {
                executable: "/bin/sh".into(),
                args: vec!["-c".into(), "echo artifact > artifact.txt".into()],
                env: vec![],
            },
            Confinement {
                read: vec![],
                write: vec![write.clone()],
                timeout: Duration::from_secs(30),
                stdout_limit: 64 * 1024,
                stderr_limit: 64 * 1024,
                services: SystemServices::None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(output.status.success());
    assert!(!output.confined, "a host without bubblewrap cannot confine");
    assert_eq!(
        std::fs::read_to_string(write.join("artifact.txt")).unwrap(),
        "artifact\n"
    );
    std::fs::remove_dir_all(&base).unwrap();
}

#[tokio::test]
async fn the_isolation_switch_does_not_change_a_confined_helper() {
    let base = std::env::temp_dir().join(unique("dim-confined-switch"));
    let write = base.join("write");
    std::fs::create_dir_all(&write).unwrap();
    let platform = confined_platform(ExecutionSettings {
        sandbox: true,
        network: true,
    });
    #[cfg(not(target_os = "macos"))]
    if !matches!(platform.sandbox_backend(), SandboxBackend::Available) {
        eprintln!("bubblewrap is not installed; the confined cases need it");
        std::fs::remove_dir_all(&base).unwrap();
        return;
    }
    let Some(bash) = bash() else {
        eprintln!("bash is not installed; the loopback probe is skipped");
        std::fs::remove_dir_all(&base).unwrap();
        return;
    };
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let script = format!(
        "if exec 3<>/dev/tcp/127.0.0.1/{port} 2>/dev/null; then echo tcp=yes; else echo tcp=no; fi\n"
    );
    let output = platform
        .spawn_confined_process(
            ConfinedSpec {
                executable: bash,
                args: vec!["-c".into(), script.into()],
                env: vec![],
            },
            Confinement {
                read: vec![],
                write: vec![write.clone()],
                timeout: Duration::from_secs(30),
                stdout_limit: 64 * 1024,
                stderr_limit: 64 * 1024,
                services: SystemServices::None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(output.confined);
    let output = String::from_utf8(output.stdout).unwrap();
    assert!(
        output.contains("tcp=no"),
        "Sandboxed · Network allowed must not lift a confined helper's denial: {output}"
    );
    std::fs::remove_dir_all(&base).unwrap();
}

#[tokio::test]
async fn a_confined_helper_leaves_no_process_after_it_exits() {
    let base = std::env::temp_dir().join(unique("dim-confined-exit"));
    let write = base.join("write");
    std::fs::create_dir_all(&write).unwrap();
    let health = Health::start(&write);
    let script = format!(
        "exec 9>{}\nsleep 100 >/dev/null 2>&1 &\necho $! >&9\nexit 0\n",
        quote(health.path())
    );
    let platform = confined_platform(switch_off());
    let output = confined(&platform, &script, &write, Duration::from_secs(30))
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{:?}",
        String::from_utf8_lossy(&output.stderr)
    );
    health.ended().await;
    std::fs::remove_dir_all(&base).unwrap();
}

/// A descendant that keeps the write ends of both pipes must not keep a
/// finished helper waiting until its timeout.
#[tokio::test]
async fn a_confined_helper_returns_when_its_root_exits_with_a_descendant_on_its_pipes() {
    let base = std::env::temp_dir().join(unique("dim-confined-drain"));
    let write = base.join("write");
    std::fs::create_dir_all(&write).unwrap();
    let health = Health::start(&write);
    let script = format!(
        "exec 9>{}\nsleep 100 &\necho $! >&9\necho done\nexit 0\n",
        quote(health.path())
    );
    let platform = confined_platform(switch_off());
    let started = std::time::Instant::now();
    let output = confined(&platform, &script, &write, Duration::from_secs(30))
        .await
        .expect("the root exited at once");
    let elapsed = started.elapsed();
    assert!(
        output.status.success(),
        "{:?}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("done"), "{stdout:?}");
    assert!(
        elapsed < Duration::from_secs(5),
        "the call took {elapsed:?} for a root that exited at once"
    );
    health.ended().await;
    std::fs::remove_dir_all(&base).unwrap();
}

#[tokio::test]
async fn a_confined_helper_returns_when_an_escaped_descendant_holds_its_pipes() {
    let Some(perl) = perl() else {
        println!("skipping the escaped-descendant probe: perl is not on PATH");
        return;
    };
    let base = std::env::temp_dir().join(unique("dim-confined-escape"));
    let write = base.join("write");
    std::fs::create_dir_all(&write).unwrap();
    let pid_file = write.join("escapee.pid");
    let escape = format!(
        "use Fcntl qw(:flock); setpgrp(0, 0); open my $f, q(>), q({}) or die; \
         flock($f, LOCK_EX) or die; syswrite($f, $$) or die; sleep 100;",
        pid_file.display()
    );
    let script = format!(
        "{} -e '{}' &\nwhile [ ! -s {} ]; do sleep 0.01; done\necho done\nexit 0\n",
        quote(&perl),
        escape,
        quote(&pid_file)
    );
    let platform = confined_platform(switch_off());
    let started = std::time::Instant::now();
    let output = confined(&platform, &script, &write, Duration::from_secs(30))
        .await
        .expect("the root exited at once");
    let elapsed = started.elapsed();
    assert!(
        output.status.success(),
        "{:?}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("done"), "{stdout:?}");
    assert!(
        elapsed < Duration::from_secs(5),
        "the call took {elapsed:?} with the drain bound at one second"
    );
    #[cfg(target_os = "linux")]
    if output.confined {
        std::fs::File::open(&pid_file)
            .unwrap()
            .try_lock()
            .expect("the descendant must release its file lock when the PID namespace ends");
        std::fs::remove_dir_all(&base).unwrap();
        return;
    }
    let pid: i32 = std::fs::read_to_string(&pid_file)
        .expect("the escapee records its pid")
        .trim()
        .parse()
        .unwrap();
    assert!(
        alive(pid),
        "the escapee {pid} ended with the group, so this probe no longer proves the limit"
    );
    // SAFETY: the probe records the pid of the process it started, and the
    // kill ends that escaped process.
    let killed = unsafe { libc::kill(pid, libc::SIGKILL) };
    assert_eq!(killed, 0, "the escaped process {pid} could not be killed");
    let released = std::fs::File::open(&pid_file).unwrap();
    let (locked, received) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = locked.send(released.lock());
    });
    received
        .recv_timeout(Duration::from_secs(5))
        .unwrap_or_else(|_| panic!("the escaped process {pid} kept its file lock"))
        .expect("the escapee must release its file lock when it dies");
    std::fs::remove_dir_all(&base).unwrap();
}

#[tokio::test]
async fn a_confined_helper_stderr_cap_kills_the_tree() {
    let base = std::env::temp_dir().join(unique("dim-confined-stderr"));
    let write = base.join("write");
    std::fs::create_dir_all(&write).unwrap();
    let health = Health::start(&write);
    let script = format!(
        "exec 9>{}\nsleep 100 &\necho $! >&9\nwhile :; do echo 0123456789abcdef >&2; done\n",
        quote(health.path())
    );
    let platform = confined_platform(switch_off());
    let result = platform
        .spawn_confined_process(
            ConfinedSpec {
                executable: "/bin/sh".into(),
                args: vec!["-c".into(), script.into()],
                env: vec![],
            },
            Confinement {
                read: vec![],
                write: vec![write.clone()],
                timeout: Duration::from_secs(30),
                stdout_limit: 64 * 1024,
                stderr_limit: 1024,
                services: SystemServices::None,
            },
            CancellationToken::new(),
        )
        .await;
    assert!(
        matches!(
            result,
            Err(ConfinedError::OutputLimit {
                stream: ConfinedStream::Stderr
            })
        ),
        "{:?}",
        result.err()
    );
    health.ended().await;
    std::fs::remove_dir_all(&base).unwrap();
}

#[tokio::test]
async fn a_confined_helper_gets_the_allowlist_plus_its_own_environment() {
    let base = std::env::temp_dir().join(unique("dim-confined-env"));
    let write = base.join("write");
    let temporary = write.join("tmp");
    std::fs::create_dir_all(&temporary).unwrap();
    let mut facts = confined_facts(switch_off());
    let path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into());
    facts.env = env(&[
        ("PATH", &path),
        ("HOME", "/service-home"),
        ("LANG", "C"),
        ("DIM_CONFINED_FIXTURE_SECRET", "service-only"),
    ]);
    let platform = testing::platform_with(facts);
    let mktemp = write.join("mktemp.txt");
    let script = format!(
        "env\nmktemp \"$TMPDIR/dim-helper.XXXXXX\" > {}\n",
        quote(&mktemp)
    );
    let output = platform
        .spawn_confined_process(
            ConfinedSpec {
                executable: "/bin/sh".into(),
                args: vec!["-c".into(), script.into()],
                env: env(&[
                    ("HELPER_ONLY", "1"),
                    ("HOME", write.to_str().unwrap()),
                    ("TMPDIR", temporary.to_str().unwrap()),
                ]),
            },
            Confinement {
                read: vec![],
                write: vec![write.clone()],
                timeout: Duration::from_secs(30),
                stdout_limit: 64 * 1024,
                stderr_limit: 64 * 1024,
                services: SystemServices::None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{:?}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = output.lines().collect();
    assert!(
        !lines
            .iter()
            .any(|line| line.starts_with("DIM_CONFINED_FIXTURE_SECRET=")),
        "the service environment reached the helper: {output}"
    );
    assert!(
        lines.contains(&"HELPER_ONLY=1"),
        "the helper's own entry is missing: {output}"
    );
    let homes: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|line| line.starts_with("HOME="))
        .collect();
    let expected = format!("HOME={}", write.display());
    assert_eq!(homes, [expected.as_str()], "unexpected HOME: {output}");
    assert!(
        lines.contains(&format!("PATH={path}").as_str()),
        "PATH is not the captured value: {output}"
    );
    assert!(
        lines.contains(&"LANG=C"),
        "LANG is not the captured value: {output}"
    );
    let created = std::fs::read_to_string(&mktemp).expect("mktemp records its file");
    let created = PathBuf::from(created.trim());
    assert!(
        created.starts_with(&temporary),
        "{created:?} is not inside the helper's TMPDIR {temporary:?}"
    );
    assert!(created.exists());
    std::fs::remove_dir_all(&base).unwrap();
}

/// The directory an installed runtime lives in, from one `fixturetool` a test
/// writes there.
fn runtime_fixture(base: &std::path::Path, name: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = base.join(name);
    std::fs::create_dir_all(&bin).unwrap();
    let tool = bin.join("fixturetool");
    std::fs::write(&tool, "#!/bin/sh\necho fixture\n").unwrap();
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

/// A platform whose shell is `/bin/sh` and whose captured environment is
/// `env`, with `toolchains` as the runtimes Dim downloaded.
fn toolchain_platform(pairs: &[(&str, &str)], toolchains: Vec<InstalledToolchain>) -> HostPlatform {
    let mut facts = HostFacts::from_process(ShellStatus::Available(ExecShellRuntime {
        executable_path: "/bin/sh".into(),
        edition: ShellEdition::Sh,
        source: ShellSource::Login,
        output_encoding: OutputEncoding::Utf8,
    }))
    .unwrap();
    facts.env = env(pairs);
    facts.toolchain = Some(ToolchainSourceHost::fixed(toolchains));
    testing::platform_with(facts)
}

/// An exec resolves a command only the toolchain source provides, and a
/// command already on the base PATH wins: the directories are appended after
/// it, never before.
#[tokio::test]
async fn an_exec_resolves_a_command_only_the_toolchain_source_provides() {
    let base = std::env::temp_dir().join(unique("dim-toolchain"));
    let bin = runtime_fixture(&base, "runtimes/node-v-test/bin");
    let installed = InstalledToolchain {
        bin: bin.clone(),
        root: bin.parent().unwrap().to_path_buf(),
    };
    let platform = toolchain_platform(&[("PATH", "/usr/bin:/bin")], vec![installed]);
    let (spec, _) = testing::build_process_spec(&platform, "command -v fixturetool", &base)
        .await
        .unwrap();
    let mut tree = testing::spawn_tree(&platform, spec).unwrap();
    let mut output = String::new();
    tree.stdout().read_to_string(&mut output).await.unwrap();
    assert!(tree.wait().await.unwrap().success());
    assert_eq!(output.trim(), bin.join("fixturetool").to_str().unwrap());

    let shadow = runtime_fixture(&base, "shadow");
    let installed = InstalledToolchain {
        bin: bin.clone(),
        root: bin.parent().unwrap().to_path_buf(),
    };
    let platform = toolchain_platform(&[("PATH", shadow.to_str().unwrap())], vec![installed]);
    let (spec, _) = testing::build_process_spec(&platform, "command -v fixturetool", &base)
        .await
        .unwrap();
    let mut tree = testing::spawn_tree(&platform, spec).unwrap();
    let mut output = String::new();
    tree.stdout().read_to_string(&mut output).await.unwrap();
    assert!(tree.wait().await.unwrap().success());
    assert_eq!(
        output.trim(),
        shadow.join("fixturetool").to_str().unwrap(),
        "a command on the base PATH is not replaced by the runtime's"
    );
    std::fs::remove_dir_all(base).unwrap();
}

fn never_cancelled() -> dim_agent_capabilities::host::CancelledFn {
    let never = CancellationToken::new();
    std::sync::Arc::new(move || {
        let never = never.clone();
        Box::pin(async move {
            never.cancelled().await;
            Ok(())
        })
    })
}

#[tokio::test]
async fn the_host_platform_service_answers_info() {
    let platform = testing::current(ShellStatus::Unavailable {
        code: "TEST",
        reason: "no shell".into(),
    });
    let root = rutis::Ctx::root_with(tokio::runtime::Handle::current());
    root.provide_as::<HostPlatform>(std::sync::Arc::new(platform.clone()))
        .unwrap();
    let face = root
        .get_at::<dyn rutis_bridge::session::HostDispatch>(&rutis_bridge::session::host_key(
            "hostPlatform",
        ))
        .expect("hostPlatform is served");
    let reply =
        rutis_bridge::session::settle(face.invoke("info", serde_json::json!([]).into()).unwrap())
            .await
            .unwrap()
            .json()
            .unwrap();
    assert_eq!(
        reply,
        serde_json::to_value(platform.info().await.unwrap()).unwrap()
    );
}

#[test]
fn public_output_has_no_event_fields() {
    assert!(
        serde_json::from_value::<OutputRequest>(serde_json::json!({
            "taskId": "task",
            "eventCursor": 0
        }))
        .is_err()
    );
    let reply = serde_json::to_value(OutputPageReply {
        text: "done".into(),
        bytes: 4,
        total_bytes: 4,
        next_cursor: None,
        truncated: false,
        retained_from: 0,
        reset: None,
    })
    .unwrap();
    assert!(reply.get("events").is_none());
    assert!(reply.get("nextEventCursor").is_none());
    assert!(reply.get("eventRetainedFrom").is_none());
    assert!(reply.get("state").is_none());
}

#[test]
fn task_failure_serializes_with_its_code() {
    assert_eq!(
        serde_json::to_value(TaskFailure::OutputWriteFailed {
            message: "disk full".into()
        })
        .unwrap(),
        serde_json::json!({"code": "output_write_failed", "message": "disk full"})
    );
    assert_eq!(
        serde_json::to_value(TaskFailure::ShellExited).unwrap(),
        serde_json::json!({"code": "shell_exited"})
    );
}

#[tokio::test]
async fn the_host_platform_service_starts_and_waits_for_a_command() {
    let dir = std::env::temp_dir().join(unique("dim-host-service"));
    std::fs::create_dir_all(&dir).unwrap();
    let root = rutis::Ctx::root_with(tokio::runtime::Handle::current());
    let catalog = dim_agent_capabilities::catalog();
    let build = Default::default();
    let names = dim_agent_runtime::Names::copy(&catalog, &build);
    let _execution = root
        .provide(ExecutionSettingsHost::fixed(Default::default()))
        .unwrap();
    let _toolchain = root.provide(ToolchainSourceHost::fixed(vec![])).unwrap();
    let plugin = root.plugin(
        HostPlatformPlugin::new(
            &names,
            HostPlatformConfig {
                execution: names.key().unwrap(),
                toolchain: names.key().unwrap(),
                exec_shell_file: None,
                home: Some(dir.clone()),
            },
        )
        .unwrap(),
    );
    (&plugin).await.unwrap();
    let platform = root.get::<HostPlatform>().unwrap();
    let face = root
        .get_at::<dyn rutis_bridge::session::HostDispatch>(&rutis_bridge::session::host_key(
            "hostPlatform",
        ))
        .unwrap();
    let invoke = |method: &'static str, request: serde_json::Value| {
        let face = face.clone();
        async move {
            rutis_bridge::session::settle(
                face.invoke(method, serde_json::json!([request]).into())
                    .unwrap(),
            )
            .await?
            .json()
        }
    };
    let path = dir.to_string_lossy().into_owned();
    let cancel = {
        let pending = rutis_bridge::session::Value::future(std::future::pending::<
            Result<rutis_bridge::session::Value, rutis_bridge::session::Error>,
        >());
        rutis_bridge::session::Value::callback(move |_| Ok(pending.clone()))
    };
    let spawn = rutis_bridge::session::settle(
        face.invoke(
            "spawn",
            rutis_bridge::session::Value::List(vec![
                serde_json::json!({
                    "taskId": "service-task",
                    "command": "printf hi",
                    "cwd": path,
                    "workspace": path,
                    "roots": [],
                    "outputDir": path,
                    "timeoutMs": 10000
                })
                .into(),
                cancel,
            ]),
        )
        .unwrap(),
    )
    .await
    .unwrap()
    .json()
    .unwrap();
    assert_eq!(spawn["taskId"], "service-task");
    let terminal = serde_json::to_value(
        platform
            .wait(
                WaitRequest {
                    task_id: "service-task".into(),
                    timeout_ms: None,
                },
                never_cancelled(),
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(terminal["status"], "exited");
    assert_eq!(terminal["text"], "hi");
    assert!(terminal.get("failure").is_none());
    assert_eq!(terminal["preview"], "hi");
    assert_eq!(terminal["outputPath"], spawn["outputPath"]);
    let page = invoke(
        "output",
        serde_json::json!({"taskId": "service-task", "limit": 16}),
    )
    .await
    .unwrap();
    assert_eq!(page["text"], "hi");
    invoke("settle", serde_json::json!({"taskId": "service-task"}))
        .await
        .unwrap();
    let missing = platform
        .wait(
            WaitRequest {
                task_id: "service-task".into(),
                timeout_ms: None,
            },
            never_cancelled(),
        )
        .await
        .unwrap_err();
    assert!(matches!(missing, HostPlatformError::TaskUnknown));

    platform
        .spawn(
            SpawnRequest {
                task_id: "long-task".into(),
                command: "seq 1 2500".into(),
                cwd: path.clone(),
                workspace: path.clone(),
                roots: Vec::new(),
                output_dir: path.clone(),
                timeout_ms: Some(10_000),
                confine: SpawnConfine::Settings,
                program: None,
                args: Vec::new(),
                stdin: SpawnStdin::Null,
                stdout: StdoutSink::Capture,
                stderr: StderrSink::Merge,
                env: Default::default(),
                remove_env_prefixes: Vec::new(),
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    let long = platform
        .wait(
            WaitRequest {
                task_id: "long-task".into(),
                timeout_ms: None,
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    assert_eq!(long.status, WaitStatus::Exited);
    let text = long.text.expect("an inline task keeps its complete text");
    assert_eq!(text.lines().count(), 2_500);
    assert!(long.preview.lines().count() <= 2_000);
    assert!(long.preview.lines().count() < text.lines().count());
    let retained = platform
        .retain_output(TaskRequest {
            task_id: "long-task".into(),
        })
        .await
        .unwrap();
    let file = std::fs::read_to_string(&retained.output_path).unwrap();
    assert_eq!(file, text);
    let page = platform
        .output(OutputRequest {
            task_id: "long-task".into(),
            cursor: None,
            limit: Some(64 * 1024),
        })
        .await
        .unwrap();
    assert_eq!(page.text, text);
    platform
        .settle(TaskRequest {
            task_id: "long-task".into(),
        })
        .await
        .unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn the_host_platform_service_serves_a_shell() {
    let dir = std::env::temp_dir().join(unique("dim-host-shell"));
    std::fs::create_dir_all(&dir).unwrap();
    let root = rutis::Ctx::root_with(tokio::runtime::Handle::current());
    let catalog = dim_agent_capabilities::catalog();
    let build = Default::default();
    let names = dim_agent_runtime::Names::copy(&catalog, &build);
    let _execution = root
        .provide(ExecutionSettingsHost::fixed(Default::default()))
        .unwrap();
    let _toolchain = root.provide(ToolchainSourceHost::fixed(vec![])).unwrap();
    let plugin = root.plugin(
        HostPlatformPlugin::new(
            &names,
            HostPlatformConfig {
                execution: names.key().unwrap(),
                toolchain: names.key().unwrap(),
                exec_shell_file: None,
                home: Some(dir.clone()),
            },
        )
        .unwrap(),
    );
    (&plugin).await.unwrap();
    let platform = root.get::<HostPlatform>().unwrap();
    let face = root
        .get_at::<dyn rutis_bridge::session::HostDispatch>(&rutis_bridge::session::host_key(
            "hostPlatform",
        ))
        .unwrap();
    let invoke = |method: &'static str, request: serde_json::Value| {
        let face = face.clone();
        async move {
            rutis_bridge::session::settle(
                face.invoke(method, serde_json::json!([request]).into())
                    .unwrap(),
            )
            .await?
            .json()
        }
    };
    let path = dir.to_string_lossy().into_owned();
    invoke(
        "shell",
        serde_json::json!({
            "taskId": "service-shell",
            "cwd": path,
            "workspace": path,
            "roots": [],
            "outputDir": path,
            "cols": 80,
            "rows": 24
        }),
    )
    .await
    .unwrap();
    invoke(
        "write",
        serde_json::json!({"taskId": "service-shell", "data": "cHJpbnRmIGhpOyBleGl0IDcK"}),
    )
    .await
    .unwrap();
    let terminal = platform
        .wait(
            WaitRequest {
                task_id: "service-shell".into(),
                timeout_ms: Some(10000),
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    assert_eq!(terminal.status, WaitStatus::Exited);
    assert_eq!(terminal.exit_code, Some(7));
    assert!(terminal.preview.contains("hi"));
    assert!(std::path::Path::new(terminal.output_path.as_deref().unwrap()).exists());
    assert!(
        std::fs::read_to_string(terminal.output_path.as_deref().unwrap())
            .unwrap()
            .contains("hi")
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(terminal.output_path.as_deref().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    let page = invoke(
        "output",
        serde_json::json!({"taskId": "service-shell", "limit": 4096}),
    )
    .await
    .unwrap();
    assert!(page["text"].as_str().unwrap().contains("hi"));
    assert!(matches!(
        platform
            .write(ShellWrite {
                task_id: "service-shell".into(),
                data: String::new(),
                command: None,
                job: None,
            })
            .await,
        Err(HostPlatformError::TaskEnded)
    ));
    invoke("settle", serde_json::json!({"taskId": "service-shell"}))
        .await
        .unwrap();
    platform
        .settle(TaskRequest {
            task_id: "service-shell".into(),
        })
        .await
        .unwrap();
    assert!(std::path::Path::new(terminal.output_path.as_deref().unwrap()).exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn the_host_platform_service_runs_a_command_with_stdin() {
    let dir = std::env::temp_dir().join(unique("dim-host-stdin"));
    std::fs::create_dir_all(&dir).unwrap();
    let root = rutis::Ctx::root_with(tokio::runtime::Handle::current());
    let catalog = dim_agent_capabilities::catalog();
    let build = Default::default();
    let names = dim_agent_runtime::Names::copy(&catalog, &build);
    let _execution = root
        .provide(ExecutionSettingsHost::fixed(Default::default()))
        .unwrap();
    let _toolchain = root.provide(ToolchainSourceHost::fixed(vec![])).unwrap();
    let plugin = root.plugin(
        HostPlatformPlugin::new(
            &names,
            HostPlatformConfig {
                execution: names.key().unwrap(),
                toolchain: names.key().unwrap(),
                exec_shell_file: None,
                home: Some(dir.clone()),
            },
        )
        .unwrap(),
    );
    (&plugin).await.unwrap();
    let platform = root.get::<HostPlatform>().unwrap();
    let never = CancellationToken::new();
    let cancelled: dim_agent_capabilities::host::CancelledFn = std::sync::Arc::new(move || {
        let never = never.clone();
        Box::pin(async move {
            never.cancelled().await;
            Ok(())
        })
    });
    let reply = platform
        .spawn_with_stdin(
            SpawnWithStdinRequest {
                command: "cat".into(),
                program: None,
                args: Vec::new(),
                cwd: path_string(&dir),
                env: Default::default(),
                remove_env_prefixes: Vec::new(),
                stdin: Some("aGk=".into()),
                timeout_ms: 10000,
                limits: OutputLimits {
                    stdout: 64 * 1024,
                    stderr: 64 * 1024,
                },
            },
            cancelled,
        )
        .await
        .unwrap();
    assert_eq!(reply.status, SpawnWithStdinStatus::Exited);
    assert_eq!(reply.exit_code, Some(0));
    assert_eq!(reply.stdout, "aGk=");
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn the_host_platform_service_runs_a_confined_helper() {
    let dir = std::env::temp_dir().join(unique("dim-host-confined"));
    std::fs::create_dir_all(&dir).unwrap();
    let root = rutis::Ctx::root_with(tokio::runtime::Handle::current());
    let catalog = dim_agent_capabilities::catalog();
    let build = Default::default();
    let names = dim_agent_runtime::Names::copy(&catalog, &build);
    let _execution = root
        .provide(ExecutionSettingsHost::fixed(Default::default()))
        .unwrap();
    let _toolchain = root.provide(ToolchainSourceHost::fixed(vec![])).unwrap();
    let plugin = root.plugin(
        HostPlatformPlugin::new(
            &names,
            HostPlatformConfig {
                execution: names.key().unwrap(),
                toolchain: names.key().unwrap(),
                exec_shell_file: None,
                home: Some(dir.clone()),
            },
        )
        .unwrap(),
    );
    (&plugin).await.unwrap();
    let platform = root.get::<HostPlatform>().unwrap();
    let never = CancellationToken::new();
    let cancelled: dim_agent_capabilities::host::CancelledFn = std::sync::Arc::new(move || {
        let never = never.clone();
        Box::pin(async move {
            never.cancelled().await;
            Ok(())
        })
    });
    let reply = platform
        .spawn_confined(
            ConfinedRequest {
                program: "/bin/sh".into(),
                args: vec!["-c".into(), "printf hi; printf err >&2".into()],
                read: vec![],
                write: vec![path_string(&dir)],
                env: Default::default(),
                timeout_ms: 10000,
                output_limit: OutputLimits {
                    stdout: 64 * 1024,
                    stderr: 64 * 1024,
                },
                services: dim_agent_capabilities::host_platform::SystemServices::None,
            },
            cancelled,
        )
        .await
        .unwrap();
    assert_eq!(reply.status, Some(0));
    assert_eq!(reply.stdout, "aGk=");
    assert_eq!(reply.stderr, "ZXJy");
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn the_host_platform_service_removes_output_and_composes_a_path() {
    let dir = std::env::temp_dir().join(unique("dim-host-remove"));
    std::fs::create_dir_all(&dir).unwrap();
    let root = rutis::Ctx::root_with(tokio::runtime::Handle::current());
    let catalog = dim_agent_capabilities::catalog();
    let build = Default::default();
    let names = dim_agent_runtime::Names::copy(&catalog, &build);
    let _execution = root
        .provide(ExecutionSettingsHost::fixed(Default::default()))
        .unwrap();
    let _toolchain = root.provide(ToolchainSourceHost::fixed(vec![])).unwrap();
    let plugin = root.plugin(
        HostPlatformPlugin::new(
            &names,
            HostPlatformConfig {
                execution: names.key().unwrap(),
                toolchain: names.key().unwrap(),
                exec_shell_file: None,
                home: Some(dir.clone()),
            },
        )
        .unwrap(),
    );
    (&plugin).await.unwrap();
    let platform = root.get::<HostPlatform>().unwrap();
    let output = dir.join(".dim/exec/session/branch");
    std::fs::create_dir_all(&output).unwrap();
    std::fs::write(output.join("command.log"), b"output").unwrap();
    platform
        .remove_output_directory(RemoveOutputDirectoryRequest {
            path: path_string(&output),
        })
        .await
        .unwrap();
    assert!(!output.exists());
    let bin = dir.join("runtimes/bin");
    std::fs::create_dir_all(&bin).unwrap();
    let with_toolchain = toolchain_platform(
        &[("PATH", "/bin")],
        vec![InstalledToolchain {
            bin,
            root: dir.join("runtimes"),
        }],
    );
    let path = with_toolchain
        .child_path(ChildPathRequest {
            directories: vec!["/opt/dim".into()],
            base: "/bin".into(),
        })
        .unwrap();
    assert!(path.contains("/opt/dim"));
    assert!(path.contains("/bin"));
    let refused = platform
        .remove_output_directory(RemoveOutputDirectoryRequest {
            path: path_string(dir.join(".dim/exec")),
        })
        .await
        .unwrap_err();
    assert!(matches!(refused, HostPlatformError::Invalid(_)));
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_wait_timeout_leaves_the_command_running() {
    let dir = std::env::temp_dir().join(unique("dim-host-wait-timeout"));
    std::fs::create_dir_all(&dir).unwrap();
    let root = rutis::Ctx::root_with(tokio::runtime::Handle::current());
    let catalog = dim_agent_capabilities::catalog();
    let build = Default::default();
    let names = dim_agent_runtime::Names::copy(&catalog, &build);
    let _execution = root
        .provide(ExecutionSettingsHost::fixed(Default::default()))
        .unwrap();
    let _toolchain = root.provide(ToolchainSourceHost::fixed(vec![])).unwrap();
    let plugin = root.plugin(
        HostPlatformPlugin::new(
            &names,
            HostPlatformConfig {
                execution: names.key().unwrap(),
                toolchain: names.key().unwrap(),
                exec_shell_file: None,
                home: Some(dir.clone()),
            },
        )
        .unwrap(),
    );
    (&plugin).await.unwrap();
    let platform = root.get::<HostPlatform>().unwrap();
    let path = dir.to_string_lossy().into_owned();
    let spawn: serde_json::Value = serde_json::to_value(
        platform
            .spawn(
                SpawnRequest {
                    task_id: "wait-timeout".into(),
                    command: "sleep 0.3".into(),
                    cwd: path_string(&dir),
                    workspace: path_string(&dir),
                    roots: Vec::new(),
                    output_dir: path_string(&dir),
                    timeout_ms: None,
                    confine: SpawnConfine::Settings,
                    program: None,
                    args: Vec::new(),
                    stdin: SpawnStdin::Null,
                    stdout: StdoutSink::Capture,
                    stderr: StderrSink::Merge,
                    env: Default::default(),
                    remove_env_prefixes: Vec::new(),
                },
                never_cancelled(),
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(spawn["taskId"], "wait-timeout");
    let first = platform
        .wait(
            WaitRequest {
                task_id: "wait-timeout".into(),
                timeout_ms: Some(10),
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    assert_eq!(first.status, WaitStatus::Running);
    let second = platform
        .wait(
            WaitRequest {
                task_id: "wait-timeout".into(),
                timeout_ms: None,
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    assert_eq!(second.status, WaitStatus::Exited);
    platform
        .settle(TaskRequest {
            task_id: "wait-timeout".into(),
        })
        .await
        .unwrap();
    let _ = path;
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn output_removal_refuses_traversal_and_links() {
    let dir = std::env::temp_dir().join(unique("dim-host-remove-safety"));
    std::fs::create_dir_all(&dir).unwrap();
    let root = rutis::Ctx::root_with(tokio::runtime::Handle::current());
    let catalog = dim_agent_capabilities::catalog();
    let build = Default::default();
    let names = dim_agent_runtime::Names::copy(&catalog, &build);
    let _execution = root
        .provide(ExecutionSettingsHost::fixed(Default::default()))
        .unwrap();
    let _toolchain = root.provide(ToolchainSourceHost::fixed(vec![])).unwrap();
    let plugin = root.plugin(
        HostPlatformPlugin::new(
            &names,
            HostPlatformConfig {
                execution: names.key().unwrap(),
                toolchain: names.key().unwrap(),
                exec_shell_file: None,
                home: Some(dir.clone()),
            },
        )
        .unwrap(),
    );
    (&plugin).await.unwrap();
    let platform = root.get::<HostPlatform>().unwrap();
    let exec_root = dir.join(".dim/exec");
    let outside = dir.join("outside");
    std::fs::create_dir_all(exec_root.join("session/branch")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("keep"), b"keep").unwrap();
    let traversal = exec_root.join("session/branch/../../outside");
    let error = platform
        .remove_output_directory(RemoveOutputDirectoryRequest {
            path: path_string(traversal),
        })
        .await
        .unwrap_err();
    assert!(matches!(error, HostPlatformError::Invalid(_)));
    assert!(outside.join("keep").exists());
    let root_error = platform
        .remove_output_directory(RemoveOutputDirectoryRequest {
            path: path_string(&exec_root),
        })
        .await
        .unwrap_err();
    assert!(matches!(root_error, HostPlatformError::Invalid(_)));
    #[cfg(unix)]
    {
        let link = exec_root.join("session/link");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let link_error = platform
            .remove_output_directory(RemoveOutputDirectoryRequest {
                path: path_string(link),
            })
            .await
            .unwrap_err();
        assert!(matches!(link_error, HostPlatformError::Invalid(_)));
        assert!(outside.join("keep").exists());
        let real = exec_root.join("session/real");
        std::fs::create_dir_all(real.join("child")).unwrap();
        let alias = exec_root.join("session/alias");
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        let component = platform
            .remove_output_directory(RemoveOutputDirectoryRequest {
                path: path_string(alias.join("child")),
            })
            .await
            .unwrap_err();
        assert!(matches!(component, HostPlatformError::Invalid(_)));
        assert!(real.join("child").exists());
    }
    platform
        .remove_output_directory(RemoveOutputDirectoryRequest {
            path: path_string(exec_root.join("session/absent")),
        })
        .await
        .unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn remove_output_directory_accepts_a_symlinked_home() {
    let dir = std::env::temp_dir().join(unique("dim-host-remove-symlink"));
    let home = dir.join("real-home");
    std::fs::create_dir_all(&home).unwrap();
    let alias = dir.join("alias-home");
    std::os::unix::fs::symlink(&home, &alias).unwrap();
    let root = rutis::Ctx::root_with(tokio::runtime::Handle::current());
    let catalog = dim_agent_capabilities::catalog();
    let build = Default::default();
    let names = dim_agent_runtime::Names::copy(&catalog, &build);
    let _execution = root
        .provide(ExecutionSettingsHost::fixed(Default::default()))
        .unwrap();
    let _toolchain = root.provide(ToolchainSourceHost::fixed(vec![])).unwrap();
    let plugin = root.plugin(
        HostPlatformPlugin::new(
            &names,
            HostPlatformConfig {
                execution: names.key().unwrap(),
                toolchain: names.key().unwrap(),
                exec_shell_file: None,
                home: Some(alias.clone()),
            },
        )
        .unwrap(),
    );
    (&plugin).await.unwrap();
    let platform = root.get::<HostPlatform>().unwrap();
    let output = alias.join(".dim/exec/session/branch");
    std::fs::create_dir_all(&output).unwrap();
    platform
        .remove_output_directory(RemoveOutputDirectoryRequest {
            path: path_string(&output),
        })
        .await
        .unwrap();
    assert!(!output.exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_shell_burst_completes_without_a_private_subscriber() {
    let dir = std::env::temp_dir().join(unique("dim-host-burst"));
    std::fs::create_dir_all(&dir).unwrap();
    let root = rutis::Ctx::root_with(tokio::runtime::Handle::current());
    let catalog = dim_agent_capabilities::catalog();
    let build = Default::default();
    let names = dim_agent_runtime::Names::copy(&catalog, &build);
    let _execution = root
        .provide(ExecutionSettingsHost::fixed(Default::default()))
        .unwrap();
    let _toolchain = root.provide(ToolchainSourceHost::fixed(vec![])).unwrap();
    let plugin = root.plugin(
        HostPlatformPlugin::new(
            &names,
            HostPlatformConfig {
                execution: names.key().unwrap(),
                toolchain: names.key().unwrap(),
                exec_shell_file: None,
                home: Some(dir.clone()),
            },
        )
        .unwrap(),
    );
    (&plugin).await.unwrap();
    let platform = root.get::<HostPlatform>().unwrap();
    platform
        .shell(ShellRequest {
            task_id: "burst-shell".into(),
            cwd: path_string(&dir),
            workspace: path_string(&dir),
            roots: Vec::new(),
            output_dir: path_string(&dir),
            cols: 80,
            rows: 24,
        })
        .await
        .unwrap();
    let token = format!("BURST-{}", uuid::Uuid::new_v4().simple());
    std::fs::write(dir.join("burst-token"), &token).unwrap();
    let burst = format!(
        "printf '%s%s\\n' '__DIM_START_aaaabbbb_' 'ccccdddd__'; seq 1 400000; printf 'OUTPUT-'; cat '{}'; printf '\\n'; printf '%s%s%d\\n' '__DIM_END_eeeefaff_' '00001111__' 0",
        dir.join("burst-token").display()
    ) + "\n";
    platform
        .write(ShellWrite {
            task_id: "burst-shell".into(),
            data: base64::engine::general_purpose::STANDARD.encode(burst.as_bytes()),
            command: Some(ShellCommandStart {
                task_id: "burst-command".into(),
                start_marker: "__DIM_START_aaaabbbb_ccccdddd__".into(),
                end_marker: "__DIM_END_eeeefaff_00001111__".into(),
            }),
            job: None,
        })
        .await
        .unwrap();
    let mut seen = false;
    let mut last = String::new();
    for _ in 0..6000 {
        let page = platform
            .output(OutputRequest {
                task_id: "burst-shell".into(),
                cursor: None,
                limit: Some(64 * 1024),
            })
            .await
            .unwrap();
        last = page.text;
        if last.contains(&token) {
            seen = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        seen,
        "the shell output never reached the public page: {last:?}"
    );
    let terminal = platform
        .wait(
            WaitRequest {
                task_id: "burst-command".into(),
                timeout_ms: Some(30_000),
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    assert_eq!(terminal.status, WaitStatus::Exited);
    platform
        .settle(TaskRequest {
            task_id: "burst-command".into(),
        })
        .await
        .unwrap();
    platform
        .kill(TaskRequest {
            task_id: "burst-shell".into(),
        })
        .await
        .unwrap();
    platform
        .settle(TaskRequest {
            task_id: "burst-shell".into(),
        })
        .await
        .unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_shell_command_capture_is_owned_by_the_host() {
    let dir = std::env::temp_dir().join(unique("dim-host-command-capture"));
    std::fs::create_dir_all(&dir).unwrap();
    let root = rutis::Ctx::root_with(tokio::runtime::Handle::current());
    let catalog = dim_agent_capabilities::catalog();
    let build = Default::default();
    let names = dim_agent_runtime::Names::copy(&catalog, &build);
    let _execution = root
        .provide(ExecutionSettingsHost::fixed(Default::default()))
        .unwrap();
    let _toolchain = root.provide(ToolchainSourceHost::fixed(vec![])).unwrap();
    let plugin = root.plugin(
        HostPlatformPlugin::new(
            &names,
            HostPlatformConfig {
                execution: names.key().unwrap(),
                toolchain: names.key().unwrap(),
                exec_shell_file: None,
                home: Some(dir.clone()),
            },
        )
        .unwrap(),
    );
    (&plugin).await.unwrap();
    let platform = root.get::<HostPlatform>().unwrap();
    platform
        .shell(ShellRequest {
            task_id: "capture-shell".into(),
            cwd: path_string(&dir),
            workspace: path_string(&dir),
            roots: Vec::new(),
            output_dir: path_string(&dir),
            cols: 80,
            rows: 24,
        })
        .await
        .unwrap();
    platform
        .write(ShellWrite {
            task_id: "capture-shell".into(),
            data: "cHJpbnRmICclcyVzXG4nICdfX0RJTV9TVEFSVF9hYWFhYmJiYl8nICdjY2NjZGRkZF9fJzsgcHJpbnRmICclcyVzJWRcbicgJ19fRElNX0VORF8xMTExMjIyMl8nICczMzMzNDQ0NF9fJyAwOyBwcmludGYgaGk7IHByaW50ZiAnJXMlcyVkXG4nICdfX0RJTV9FTkRfZWVlZWZmZmZfJyAnMDAwMDExMTFfXycgMAo=".into(),
            command: Some(ShellCommandStart {
                task_id: "owner-command".into(),
                start_marker: "__DIM_START_aaaabbbb_ccccdddd__".into(),
                end_marker: "__DIM_END_eeeeffff_00001111__".into(),
            }),
            job: None,
        })
        .await
        .unwrap();
    let finished = platform
        .wait(
            WaitRequest {
                task_id: "owner-command".into(),
                timeout_ms: Some(10_000),
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    assert_eq!(finished.status, WaitStatus::Exited);
    let page = platform
        .output(OutputRequest {
            task_id: "owner-command".into(),
            cursor: None,
            limit: Some(4096),
        })
        .await
        .unwrap();
    assert!(page.text.contains("hi"), "{:?}", page.text);
    assert!(!page.text.contains("11112222"), "{:?}", page.text);
    let tail = platform
        .tail(TaskRequest {
            task_id: "owner-command".into(),
        })
        .await
        .unwrap();
    assert!(tail.text.contains("hi"), "{:?}", tail.text);
    let retained = platform
        .retain_output(TaskRequest {
            task_id: "owner-command".into(),
        })
        .await
        .unwrap();
    assert!(retained.output_path.ends_with(".log"));
    platform
        .settle(TaskRequest {
            task_id: "owner-command".into(),
        })
        .await
        .unwrap();
    let failing = "printf '%s%s' '__DIM_START_aaaabbbb_' 'ccccdddd__'; false; printf '%s%s%d\\n' '__DIM_END_eeeeffff_' '00001111__' 3\n";
    platform
        .write(ShellWrite {
            task_id: "capture-shell".into(),
            data: base64::engine::general_purpose::STANDARD.encode(failing.as_bytes()),
            command: Some(ShellCommandStart {
                task_id: "failing-command".into(),
                start_marker: "__DIM_START_aaaabbbb_ccccdddd__".into(),
                end_marker: "__DIM_END_eeeeffff_00001111__".into(),
            }),
            job: None,
        })
        .await
        .unwrap();
    let failed = platform
        .wait(
            WaitRequest {
                task_id: "failing-command".into(),
                timeout_ms: Some(10_000),
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    assert_eq!(failed.status, WaitStatus::Failed);
    assert_eq!(failed.exit_code, Some(3));
    assert_eq!(failed.failure, Some(TaskFailure::CommandFailed));
    assert_eq!(failed.text, None);
    platform
        .settle(TaskRequest {
            task_id: "failing-command".into(),
        })
        .await
        .unwrap();
    let capped = "printf '%s%s' '__DIM_START_22223333_' '44445555__'; head -c 65533 /dev/zero | tr '\\0' a; printf '\\n\\303\\251\\n'; printf '%s%s%d\\n' '__DIM_END_66667777_' '88889999__' 0\n";
    platform
        .write(ShellWrite {
            task_id: "capture-shell".into(),
            data: base64::engine::general_purpose::STANDARD.encode(capped.as_bytes()),
            command: Some(ShellCommandStart {
                task_id: "capped-command".into(),
                start_marker: "__DIM_START_22223333_44445555__".into(),
                end_marker: "__DIM_END_66667777_88889999__".into(),
            }),
            job: None,
        })
        .await
        .unwrap();
    let capped_end = platform
        .wait(
            WaitRequest {
                task_id: "capped-command".into(),
                timeout_ms: Some(10_000),
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    assert_eq!(capped_end.status, WaitStatus::Exited);
    let inside = platform
        .output(OutputRequest {
            task_id: "capped-command".into(),
            cursor: Some(65_535),
            limit: Some(16),
        })
        .await
        .unwrap();
    assert!(inside.text.is_empty(), "{:?}", inside.text);
    assert_eq!(inside.bytes, 0);
    assert_eq!(inside.total_bytes, capped_end.output_bytes);
    assert!(inside.next_cursor.is_none());
    let whole = platform
        .output(OutputRequest {
            task_id: "capped-command".into(),
            cursor: Some(65_534),
            limit: Some(16),
        })
        .await
        .unwrap();
    assert_eq!(whole.text, "é");
    assert_eq!(whole.total_bytes, capped_end.output_bytes);
    assert_eq!(whole.bytes, 2);
    platform
        .settle(TaskRequest {
            task_id: "capped-command".into(),
        })
        .await
        .unwrap();
    let long = "printf '%s%s\\n' '__DIM_START_aaaabbbb_' 'ccccdddd__'; sleep 30\n";
    platform
        .write(ShellWrite {
            task_id: "capture-shell".into(),
            data: base64::engine::general_purpose::STANDARD.encode(long.as_bytes()),
            command: Some(ShellCommandStart {
                task_id: "long-command".into(),
                start_marker: "__DIM_START_aaaabbbb_ccccdddd__".into(),
                end_marker: "__DIM_END_eeeefaff_00001111__".into(),
            }),
            job: None,
        })
        .await
        .unwrap();
    let second = platform
        .write(ShellWrite {
            task_id: "capture-shell".into(),
            data: base64::engine::general_purpose::STANDARD.encode(b"echo second\n"),
            command: Some(ShellCommandStart {
                task_id: "second-command".into(),
                start_marker: "__DIM_START_11112222_33334444__".into(),
                end_marker: "__DIM_END_55556666_77778888__".into(),
            }),
            job: None,
        })
        .await;
    assert!(matches!(second, Err(HostPlatformError::TaskRunning)));
    let retained = platform
        .retain_output(TaskRequest {
            task_id: "capture-shell".into(),
        })
        .await
        .unwrap();
    platform
        .kill(TaskRequest {
            task_id: "capture-shell".into(),
        })
        .await
        .unwrap();
    platform
        .settle(TaskRequest {
            task_id: "capture-shell".into(),
        })
        .await
        .unwrap();
    assert!(std::path::Path::new(&retained.output_path).exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_job_write_terminalizes_and_reads_its_output() {
    let dir = std::env::temp_dir().join(unique("dim-host-job"));
    std::fs::create_dir_all(&dir).unwrap();
    let root = rutis::Ctx::root_with(tokio::runtime::Handle::current());
    let catalog = dim_agent_capabilities::catalog();
    let build = Default::default();
    let names = dim_agent_runtime::Names::copy(&catalog, &build);
    let _execution = root
        .provide(ExecutionSettingsHost::fixed(Default::default()))
        .unwrap();
    let _toolchain = root.provide(ToolchainSourceHost::fixed(vec![])).unwrap();
    let plugin = root.plugin(
        HostPlatformPlugin::new(
            &names,
            HostPlatformConfig {
                execution: names.key().unwrap(),
                toolchain: names.key().unwrap(),
                exec_shell_file: None,
                home: Some(dir.clone()),
            },
        )
        .unwrap(),
    );
    (&plugin).await.unwrap();
    let platform = root.get::<HostPlatform>().unwrap();
    platform
        .shell(ShellRequest {
            task_id: "job-shell".into(),
            cwd: path_string(&dir),
            workspace: path_string(&dir),
            roots: Vec::new(),
            output_dir: path_string(&dir),
            cols: 80,
            rows: 24,
        })
        .await
        .unwrap();
    let missing_parent = dir.join("missing").join("job-2.log");
    let invalid = platform
        .write(ShellWrite {
            task_id: "job-shell".into(),
            data: base64::engine::general_purpose::STANDARD.encode(b"printf 'x'\n"),
            command: None,
            job: Some(ShellJobStart {
                task_id: "job-2".into(),
                end_marker: "__DIM_END_aaaabbbb_ccccdddd__".into(),
                output_path: missing_parent.to_string_lossy().into_owned(),
            }),
        })
        .await;
    assert!(matches!(invalid, Err(HostPlatformError::Invalid(_))));
    let output_path = dir.join("job-1.log");
    let line = format!(
        "printf '\\033'; printf '\\033['; printf '\\033[2~'; printf '\\033]0;t\\033\\\\'; printf 'job-output\\n' > '{}'; printf '%s%s%d\\n' '__DIM_END_aaaabbbb_' 'ccccdddd__' 0\n",
        output_path.display()
    );
    platform
        .write(ShellWrite {
            task_id: "job-shell".into(),
            data: base64::engine::general_purpose::STANDARD.encode(line.as_bytes()),
            command: None,
            job: Some(ShellJobStart {
                task_id: "job-1".into(),
                end_marker: "__DIM_END_aaaabbbb_ccccdddd__".into(),
                output_path: output_path.to_string_lossy().into_owned(),
            }),
        })
        .await
        .unwrap();
    let reply = platform
        .wait(
            WaitRequest {
                task_id: "job-1".into(),
                timeout_ms: Some(5_000),
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    assert_eq!(reply.status, WaitStatus::Exited, "job reply: {reply:?}");
    assert_eq!(reply.exit_code, Some(0));
    let page = platform
        .output(OutputRequest {
            task_id: "job-1".into(),
            cursor: None,
            limit: Some(16 * 1024),
        })
        .await
        .unwrap();
    assert!(page.text.contains("job-output"), "{}", page.text);
    platform
        .settle(TaskRequest {
            task_id: "job-1".into(),
        })
        .await
        .unwrap();
    let reused = platform
        .write(ShellWrite {
            task_id: "job-shell".into(),
            data: base64::engine::general_purpose::STANDARD.encode(b"printf 'again'\n"),
            command: None,
            job: Some(ShellJobStart {
                task_id: "job-1".into(),
                end_marker: "__DIM_END_aaaabbbb_ccccdddd__".into(),
                output_path: output_path.to_string_lossy().into_owned(),
            }),
        })
        .await;
    assert!(matches!(reused, Err(HostPlatformError::TaskExists)));
    platform
        .kill(TaskRequest {
            task_id: "job-shell".into(),
        })
        .await
        .unwrap();
    platform
        .settle(TaskRequest {
            task_id: "job-shell".into(),
        })
        .await
        .unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

/// A job whose pid never arrives answers a bounded `task_running` and keeps its
/// record running; the shell's sweep writes its terminal.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_job_without_a_pid_stays_running_until_the_shell_sweep() {
    let dir = std::env::temp_dir().join(unique("dim-host-job-pid"));
    std::fs::create_dir_all(&dir).unwrap();
    let root = rutis::Ctx::root_with(tokio::runtime::Handle::current());
    let catalog = dim_agent_capabilities::catalog();
    let build = Default::default();
    let names = dim_agent_runtime::Names::copy(&catalog, &build);
    let _execution = root
        .provide(ExecutionSettingsHost::fixed(Default::default()))
        .unwrap();
    let _toolchain = root.provide(ToolchainSourceHost::fixed(vec![])).unwrap();
    let plugin = root.plugin(
        HostPlatformPlugin::new(
            &names,
            HostPlatformConfig {
                execution: names.key().unwrap(),
                toolchain: names.key().unwrap(),
                exec_shell_file: None,
                home: Some(dir.clone()),
            },
        )
        .unwrap(),
    );
    (&plugin).await.unwrap();
    let platform = root.get::<HostPlatform>().unwrap();
    platform
        .shell(ShellRequest {
            task_id: "pid-shell".into(),
            cwd: path_string(&dir),
            workspace: path_string(&dir),
            roots: Vec::new(),
            output_dir: path_string(&dir),
            cols: 80,
            rows: 24,
        })
        .await
        .unwrap();
    let output_path = dir.join("job-1.log");
    platform
        .write(ShellWrite {
            task_id: "pid-shell".into(),
            data: base64::engine::general_purpose::STANDARD.encode(b"sleep 30\n"),
            command: None,
            job: Some(ShellJobStart {
                task_id: "job-1".into(),
                end_marker: "__DIM_END_aaaabbbb_ccccdddd__".into(),
                output_path: output_path.to_string_lossy().into_owned(),
            }),
        })
        .await
        .unwrap();

    let started = std::time::Instant::now();
    let killed = platform
        .kill(TaskRequest {
            task_id: "job-1".into(),
        })
        .await;
    assert!(
        matches!(killed, Err(HostPlatformError::TaskRunning)),
        "{killed:?}"
    );
    assert!(
        started.elapsed() >= std::time::Duration::from_millis(1_800),
        "the stop must be bounded by the pid wait: {:?}",
        started.elapsed()
    );
    let reply = platform
        .wait(
            WaitRequest {
                task_id: "job-1".into(),
                timeout_ms: Some(0),
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    assert_eq!(reply.status, WaitStatus::Running, "{reply:?}");

    platform
        .kill(TaskRequest {
            task_id: "pid-shell".into(),
        })
        .await
        .unwrap();
    let reply = platform
        .wait(
            WaitRequest {
                task_id: "job-1".into(),
                timeout_ms: Some(5_000),
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    assert_eq!(reply.status, WaitStatus::Failed, "{reply:?}");
    assert!(
        matches!(
            reply.failure,
            Some(TaskFailure::ShellExited | TaskFailure::ShellReset)
        ),
        "{reply:?}"
    );
    platform
        .settle(TaskRequest {
            task_id: "pid-shell".into(),
        })
        .await
        .unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_program_with_piped_stdin_answers_read() {
    let base = std::env::temp_dir().join(unique("dim-piped-stdin"));
    std::fs::create_dir_all(&base).unwrap();
    let platform = testing::current(ShellStatus::Unavailable {
        code: "test",
        reason: String::new(),
    });
    let task_id = "piped".to_owned();
    platform
        .spawn(
            SpawnRequest {
                task_id: task_id.clone(),
                command: String::new(),
                program: Some("/bin/cat".into()),
                args: Vec::new(),
                cwd: path_string(&base),
                workspace: path_string(&base),
                roots: Vec::new(),
                output_dir: path_string(&base),
                timeout_ms: None,
                confine: SpawnConfine::None,
                stdin: SpawnStdin::Pipe,
                stdout: StdoutSink::Capture,
                stderr: StderrSink::Merge,
                env: Default::default(),
                remove_env_prefixes: Vec::new(),
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    platform
        .write(ShellWrite {
            task_id: task_id.clone(),
            data: base64::engine::general_purpose::STANDARD.encode(b"hi\n"),
            command: None,
            job: None,
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let page = platform
        .output(OutputRequest {
            task_id,
            cursor: Some(0),
            limit: Some(1_024),
        })
        .await
        .unwrap();
    assert_eq!(page.text, "hi\n");
    std::fs::remove_dir_all(base).unwrap();
}

#[tokio::test]
async fn stderr_tail_keeps_the_task_output_to_stdout() {
    let base = std::env::temp_dir().join(unique("dim-stderr-tail"));
    std::fs::create_dir_all(&base).unwrap();
    let platform = testing::current(ShellStatus::Unavailable {
        code: "test",
        reason: String::new(),
    });
    let task_id = "split".to_owned();
    platform
        .spawn(
            SpawnRequest {
                task_id: task_id.clone(),
                command: String::new(),
                program: Some("/bin/sh".into()),
                args: vec!["-c".into(), "printf out; printf err >&2".into()],
                cwd: path_string(&base),
                workspace: path_string(&base),
                roots: Vec::new(),
                output_dir: path_string(&base),
                timeout_ms: None,
                confine: SpawnConfine::None,
                stdin: SpawnStdin::Null,
                stdout: StdoutSink::Capture,
                stderr: StderrSink::Tail { bytes: 1024 },
                env: Default::default(),
                remove_env_prefixes: Vec::new(),
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    let reply = platform
        .wait(
            WaitRequest {
                task_id: task_id.clone(),
                timeout_ms: None,
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    assert_eq!(reply.status, WaitStatus::Exited);
    assert_eq!(reply.exit_code, Some(0));
    assert_eq!(reply.text.as_deref(), Some("out"));
    let tail = platform
        .stderr_tail(StderrTailRequest {
            task_id: task_id.clone(),
            limit: None,
        })
        .await
        .unwrap();
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(tail.data)
            .unwrap(),
        b"err"
    );
    assert!(!tail.truncated);
    platform.settle(TaskRequest { task_id }).await.unwrap();
    std::fs::remove_dir_all(base).unwrap();
}

#[tokio::test]
async fn closing_a_piped_stdin_ends_the_command() {
    let base = std::env::temp_dir().join(unique("dim-close-stdin"));
    std::fs::create_dir_all(&base).unwrap();
    let platform = testing::current(ShellStatus::Unavailable {
        code: "test",
        reason: String::new(),
    });
    let task_id = "piped-close".to_owned();
    platform
        .spawn(
            SpawnRequest {
                task_id: task_id.clone(),
                command: String::new(),
                program: Some("/bin/cat".into()),
                args: Vec::new(),
                cwd: path_string(&base),
                workspace: path_string(&base),
                roots: Vec::new(),
                output_dir: path_string(&base),
                timeout_ms: None,
                confine: SpawnConfine::None,
                stdin: SpawnStdin::Pipe,
                stdout: StdoutSink::Capture,
                stderr: StderrSink::Merge,
                env: Default::default(),
                remove_env_prefixes: Vec::new(),
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    platform
        .write(ShellWrite {
            task_id: task_id.clone(),
            data: base64::engine::general_purpose::STANDARD.encode(b"hi\n"),
            command: None,
            job: None,
        })
        .await
        .unwrap();
    platform
        .close_stdin(TaskRequest {
            task_id: task_id.clone(),
        })
        .await
        .unwrap();
    let reply = platform
        .wait(
            WaitRequest {
                task_id: task_id.clone(),
                timeout_ms: None,
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    assert_eq!(reply.status, WaitStatus::Exited);
    assert_eq!(reply.exit_code, Some(0));
    assert!(
        reply
            .text
            .as_deref()
            .is_some_and(|text| text.contains("hi"))
    );
    platform.settle(TaskRequest { task_id }).await.unwrap();
    std::fs::remove_dir_all(base).unwrap();
}

#[tokio::test]
async fn env_prefix_removal_drops_every_matching_name() {
    let base = std::env::temp_dir().join(unique("dim-env-prefix"));
    std::fs::create_dir_all(&base).unwrap();
    let mut facts = HostFacts::from_process(ShellStatus::Unavailable {
        code: "test",
        reason: String::new(),
    })
    .unwrap();
    facts.env = vec![
        ("PATH".into(), std::env::var_os("PATH").unwrap_or_default()),
        ("GIT_DIR".into(), "/spoof".into()),
        ("GIT_WORK_TREE".into(), "/spoof".into()),
        ("KEEP_ME".into(), "1".into()),
    ];
    let platform = testing::platform_with(facts);
    let task_id = "env".to_owned();
    platform
        .spawn(
            SpawnRequest {
                task_id: task_id.clone(),
                command: String::new(),
                program: Some("/bin/sh".into()),
                args: vec!["-c".into(), "env".into()],
                cwd: path_string(&base),
                workspace: path_string(&base),
                roots: Vec::new(),
                output_dir: path_string(&base),
                timeout_ms: None,
                confine: SpawnConfine::None,
                stdin: SpawnStdin::Null,
                stdout: StdoutSink::Capture,
                stderr: StderrSink::Merge,
                env: Default::default(),
                remove_env_prefixes: vec!["GIT_".into()],
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    let reply = platform
        .wait(
            WaitRequest {
                task_id: task_id.clone(),
                timeout_ms: None,
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    let text = reply.text.as_deref().unwrap_or_default();
    assert!(text.contains("KEEP_ME=1"), "{text}");
    assert!(!text.contains("GIT_DIR"), "{text}");
    assert!(!text.contains("GIT_WORK_TREE"), "{text}");
    platform.settle(TaskRequest { task_id }).await.unwrap();
    std::fs::remove_dir_all(base).unwrap();
}

#[tokio::test]
async fn confine_none_starts_without_the_sandbox() {
    let base = std::env::temp_dir().join(unique("dim-confine-none"));
    std::fs::create_dir_all(&base).unwrap();
    let mut facts = HostFacts::from_process(ShellStatus::Unavailable {
        code: "test",
        reason: String::new(),
    })
    .unwrap();
    facts.execution = Some(ExecutionSettingsHost::fixed(ExecutionSettings {
        sandbox: true,
        network: false,
    }));
    let platform = testing::platform_with(facts);
    let task_id = "unconfined".to_owned();
    platform
        .spawn(
            SpawnRequest {
                task_id: task_id.clone(),
                command: String::new(),
                program: Some("/bin/sh".into()),
                args: vec!["-c".into(), "printf ran".into()],
                cwd: path_string(&base),
                workspace: path_string(&base),
                roots: Vec::new(),
                output_dir: path_string(&base),
                timeout_ms: None,
                confine: SpawnConfine::None,
                stdin: SpawnStdin::Null,
                stdout: StdoutSink::Capture,
                stderr: StderrSink::Merge,
                env: Default::default(),
                remove_env_prefixes: Vec::new(),
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    let reply = platform
        .wait(
            WaitRequest {
                task_id: task_id.clone(),
                timeout_ms: None,
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    assert_eq!(reply.text.as_deref(), Some("ran"));
    platform.settle(TaskRequest { task_id }).await.unwrap();
    std::fs::remove_dir_all(base).unwrap();
}

#[tokio::test]
async fn an_escaped_descendant_holding_stderr_does_not_block_the_terminal() {
    let base = std::env::temp_dir().join(unique("dim-stderr-escaped"));
    std::fs::create_dir_all(&base).unwrap();
    let platform = testing::current(ShellStatus::Unavailable {
        code: "test",
        reason: String::new(),
    });
    let task_id = "escaped".to_owned();
    platform
        .spawn(
            SpawnRequest {
                task_id: task_id.clone(),
                command: String::new(),
                program: Some("/bin/sh".into()),
                args: vec!["-c".into(), "sleep 0.2 & printf out".into()],
                cwd: path_string(&base),
                workspace: path_string(&base),
                roots: Vec::new(),
                output_dir: path_string(&base),
                timeout_ms: None,
                confine: SpawnConfine::None,
                stdin: SpawnStdin::Null,
                stdout: StdoutSink::Capture,
                stderr: StderrSink::Tail { bytes: 1024 },
                env: Default::default(),
                remove_env_prefixes: Vec::new(),
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    let started = std::time::Instant::now();
    let reply = tokio::time::timeout(
        Duration::from_secs(2),
        platform.wait(
            WaitRequest {
                task_id: task_id.clone(),
                timeout_ms: None,
            },
            never_cancelled(),
        ),
    )
    .await
    .expect("the stderr pump ends after the grace")
    .unwrap();
    assert_eq!(reply.status, WaitStatus::Exited);
    assert!(started.elapsed() < Duration::from_secs(2));
    platform.settle(TaskRequest { task_id }).await.unwrap();
    std::fs::remove_dir_all(base).unwrap();
}

#[tokio::test]
async fn an_explicit_path_keeps_the_managed_runtime_fallback() {
    use std::os::unix::fs::PermissionsExt;
    let base = std::env::temp_dir().join(unique("dim-path-fallback"));
    let shadow = base.join("shadow");
    let runtime = base.join("runtimes/fallback/bin");
    for (dir, tool, text) in [
        (&shadow, "fixturetool", "shadow"),
        (&shadow, "tool", "shadow-tool"),
        (&runtime, "fixturetool", "runtime"),
        (&runtime, "fallbackonly", "runtime-only"),
    ] {
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(tool);
        std::fs::write(&path, format!("#!/bin/sh\necho {text}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let platform = toolchain_platform(
        &[("PATH", "/usr/bin:/bin")],
        vec![InstalledToolchain {
            bin: runtime.clone(),
            root: runtime.parent().unwrap().to_path_buf(),
        }],
    );
    let task_id = "fallback".to_owned();
    platform
        .spawn(
            SpawnRequest {
                task_id: task_id.clone(),
                command: String::new(),
                program: Some("/bin/sh".into()),
                args: vec![
                    "-c".into(),
                    "command -v fixturetool; command -v fallbackonly".into(),
                ],
                cwd: path_string(&base),
                workspace: path_string(&base),
                roots: Vec::new(),
                output_dir: path_string(&base),
                timeout_ms: None,
                confine: SpawnConfine::None,
                stdin: SpawnStdin::Null,
                stdout: StdoutSink::Capture,
                stderr: StderrSink::Merge,
                env: [(
                    "PATH".to_owned(),
                    Some(shadow.to_string_lossy().into_owned()),
                )]
                .into(),
                remove_env_prefixes: Vec::new(),
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    let reply = platform
        .wait(
            WaitRequest {
                task_id: task_id.clone(),
                timeout_ms: None,
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    let text = reply.text.as_deref().unwrap_or_default();
    assert!(
        text.contains(&shadow.join("fixturetool").to_string_lossy().into_owned()),
        "the explicit PATH wins: {text}"
    );
    assert!(
        text.contains(&runtime.join("fallbackonly").to_string_lossy().into_owned()),
        "the managed runtime remains a fallback: {text}"
    );
    platform.settle(TaskRequest { task_id }).await.unwrap();
    std::fs::remove_dir_all(base).unwrap();
}

async fn read_pipe(platform: &HostPlatform, task_id: &str) -> Vec<u8> {
    let mut output = Vec::new();
    loop {
        let reply = platform
            .read_output(
                ReadOutputRequest {
                    task_id: task_id.to_owned(),
                    wait_ms: Some(1_000),
                    limit: Some(64 * 1024),
                },
                never_cancelled(),
            )
            .await
            .unwrap();
        output.extend(
            base64::engine::general_purpose::STANDARD
                .decode(reply.data)
                .unwrap(),
        );
        if reply.eof {
            return output;
        }
    }
}

#[tokio::test]
async fn a_piped_stdout_keeps_reading_past_the_capture_budget() {
    let base = std::env::temp_dir().join(unique("dim-pipe-long"));
    std::fs::create_dir_all(&base).unwrap();
    let platform = testing::current(ShellStatus::Unavailable {
        code: "test",
        reason: String::new(),
    });
    let task_id = "long-pipe".to_owned();
    let reply = platform
        .spawn(
            SpawnRequest {
                task_id: task_id.clone(),
                command: String::new(),
                program: Some("/bin/sh".into()),
                args: vec![
                    "-c".into(),
                    "dd if=/dev/zero bs=1048576 count=65 2>/dev/null; printf END".into(),
                ],
                cwd: path_string(&base),
                workspace: path_string(&base),
                roots: Vec::new(),
                output_dir: path_string(&base),
                timeout_ms: None,
                confine: SpawnConfine::None,
                stdin: SpawnStdin::Null,
                stdout: StdoutSink::Pipe,
                stderr: StderrSink::Tail { bytes: 1024 },
                env: Default::default(),
                remove_env_prefixes: Vec::new(),
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    assert!(reply.output_path.is_none(), "a pipe has no capture path");
    let output = read_pipe(&platform, &task_id).await;
    assert_eq!(output.len(), 65 * 1024 * 1024 + 3);
    assert!(output.ends_with(b"END"));
    let terminal = platform
        .wait(
            WaitRequest {
                task_id: task_id.clone(),
                timeout_ms: None,
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    assert_eq!(terminal.status, WaitStatus::Exited);
    platform.settle(TaskRequest { task_id }).await.unwrap();
    std::fs::remove_dir_all(base).unwrap();
}

#[tokio::test]
async fn a_piped_stdout_preserves_unicode_and_reports_eof() {
    let base = std::env::temp_dir().join(unique("dim-pipe-unicode"));
    std::fs::create_dir_all(&base).unwrap();
    let platform = testing::current(ShellStatus::Unavailable {
        code: "test",
        reason: String::new(),
    });
    let task_id = "unicode".to_owned();
    platform
        .spawn(
            SpawnRequest {
                task_id: task_id.clone(),
                command: String::new(),
                program: Some("/bin/sh".into()),
                args: vec!["-c".into(), "printf 'héllo 世界￺'".into()],
                cwd: path_string(&base),
                workspace: path_string(&base),
                roots: Vec::new(),
                output_dir: path_string(&base),
                timeout_ms: None,
                confine: SpawnConfine::None,
                stdin: SpawnStdin::Null,
                stdout: StdoutSink::Pipe,
                stderr: StderrSink::Tail { bytes: 1024 },
                env: Default::default(),
                remove_env_prefixes: Vec::new(),
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    let output = read_pipe(&platform, &task_id).await;
    assert_eq!(
        String::from_utf8(output).unwrap(),
        "héllo 世界\u{fffa}",
        "every Unicode scalar crosses unchanged"
    );
    let empty = platform
        .read_output(
            ReadOutputRequest {
                task_id: task_id.clone(),
                wait_ms: Some(0),
                limit: Some(1024),
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    assert!(empty.eof);
    assert!(empty.data.is_empty());
    platform
        .wait(
            WaitRequest {
                task_id: task_id.clone(),
                timeout_ms: None,
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    platform.settle(TaskRequest { task_id }).await.unwrap();
    std::fs::remove_dir_all(base).unwrap();
}

#[tokio::test]
async fn a_capture_and_a_pipe_reject_each_others_reads() {
    let base = std::env::temp_dir().join(unique("dim-pipe-mismatch"));
    std::fs::create_dir_all(&base).unwrap();
    let platform = testing::current(ShellStatus::Unavailable {
        code: "test",
        reason: String::new(),
    });
    let capture = "captured".to_owned();
    platform
        .spawn(
            SpawnRequest {
                task_id: capture.clone(),
                command: String::new(),
                program: Some("/bin/sh".into()),
                args: vec!["-c".into(), "printf hi".into()],
                cwd: path_string(&base),
                workspace: path_string(&base),
                roots: Vec::new(),
                output_dir: path_string(&base),
                timeout_ms: None,
                confine: SpawnConfine::None,
                stdin: SpawnStdin::Null,
                stdout: StdoutSink::Capture,
                stderr: StderrSink::Merge,
                env: Default::default(),
                remove_env_prefixes: Vec::new(),
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    assert!(matches!(
        platform
            .read_output(
                ReadOutputRequest {
                    task_id: capture.clone(),
                    wait_ms: Some(0),
                    limit: Some(8),
                },
                never_cancelled(),
            )
            .await,
        Err(HostPlatformError::OutputUnavailable(_))
    ));
    assert!(matches!(
        platform
            .stderr_tail(StderrTailRequest {
                task_id: capture.clone(),
                limit: None,
            })
            .await,
        Err(HostPlatformError::OutputUnavailable(_))
    ));
    platform
        .wait(
            WaitRequest {
                task_id: capture.clone(),
                timeout_ms: None,
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    platform
        .settle(TaskRequest { task_id: capture })
        .await
        .unwrap();

    let piped = "piped".to_owned();
    platform
        .spawn(
            SpawnRequest {
                task_id: piped.clone(),
                command: String::new(),
                program: Some("/bin/sh".into()),
                args: vec!["-c".into(), "printf hi".into()],
                cwd: path_string(&base),
                workspace: path_string(&base),
                roots: Vec::new(),
                output_dir: path_string(&base),
                timeout_ms: None,
                confine: SpawnConfine::None,
                stdin: SpawnStdin::Null,
                stdout: StdoutSink::Pipe,
                stderr: StderrSink::Tail { bytes: 1024 },
                env: Default::default(),
                remove_env_prefixes: Vec::new(),
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    assert!(matches!(
        platform
            .output(OutputRequest {
                task_id: piped.clone(),
                cursor: None,
                limit: None,
            })
            .await,
        Err(HostPlatformError::OutputUnavailable(_))
    ));
    assert!(matches!(
        platform
            .tail(TaskRequest {
                task_id: piped.clone(),
            })
            .await,
        Err(HostPlatformError::OutputUnavailable(_))
    ));
    assert!(matches!(
        platform
            .retain_output(TaskRequest {
                task_id: piped.clone(),
            })
            .await,
        Err(HostPlatformError::OutputUnavailable(_))
    ));
    let terminal = platform
        .wait(
            WaitRequest {
                task_id: piped.clone(),
                timeout_ms: None,
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    assert!(terminal.text.is_none(), "a pipe has no captured text");
    assert!(matches!(
        platform
            .output(OutputRequest {
                task_id: piped.clone(),
                cursor: None,
                limit: None,
            })
            .await,
        Err(HostPlatformError::OutputUnavailable(_))
    ));
    assert!(matches!(
        platform
            .tail(TaskRequest {
                task_id: piped.clone(),
            })
            .await,
        Err(HostPlatformError::OutputUnavailable(_))
    ));
    platform
        .settle(TaskRequest { task_id: piped })
        .await
        .unwrap();
    std::fs::remove_dir_all(base).unwrap();
}

#[tokio::test]
async fn a_stderr_tail_is_bounded_and_reports_truncation() {
    let base = std::env::temp_dir().join(unique("dim-stderr-bounded"));
    std::fs::create_dir_all(&base).unwrap();
    let platform = testing::current(ShellStatus::Unavailable {
        code: "test",
        reason: String::new(),
    });
    let task_id = "bounded".to_owned();
    platform
        .spawn(
            SpawnRequest {
                task_id: task_id.clone(),
                command: String::new(),
                program: Some("/bin/sh".into()),
                args: vec![
                    "-c".into(),
                    "i=0; while [ $i -lt 5000 ]; do printf x >&2; i=$((i+1)); done; printf END >&2"
                        .into(),
                ],
                cwd: path_string(&base),
                workspace: path_string(&base),
                roots: Vec::new(),
                output_dir: path_string(&base),
                timeout_ms: None,
                confine: SpawnConfine::None,
                stdin: SpawnStdin::Null,
                stdout: StdoutSink::Capture,
                stderr: StderrSink::Tail { bytes: 1024 },
                env: Default::default(),
                remove_env_prefixes: Vec::new(),
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    platform
        .wait(
            WaitRequest {
                task_id: task_id.clone(),
                timeout_ms: None,
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    let tail = platform
        .stderr_tail(StderrTailRequest {
            task_id: task_id.clone(),
            limit: Some(1024),
        })
        .await
        .unwrap();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(tail.data)
        .unwrap();
    assert_eq!(bytes.len(), 1024);
    assert!(tail.truncated);
    assert!(bytes.ends_with(b"END"));
    let short = platform
        .stderr_tail(StderrTailRequest {
            task_id: task_id.clone(),
            limit: Some(16),
        })
        .await
        .unwrap();
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(short.data)
            .unwrap()
            .len(),
        16
    );
    assert!(short.truncated);
    platform.settle(TaskRequest { task_id }).await.unwrap();
    std::fs::remove_dir_all(base).unwrap();
}

#[tokio::test]
async fn a_bad_pipe_or_tail_shape_is_invalid() {
    let base = std::env::temp_dir().join(unique("dim-pipe-invalid"));
    std::fs::create_dir_all(&base).unwrap();
    let platform = testing::current(ShellStatus::Unavailable {
        code: "test",
        reason: String::new(),
    });
    for stderr in [
        StderrSink::Tail { bytes: 0 },
        StderrSink::Tail {
            bytes: 2 * 1024 * 1024,
        },
    ] {
        let invalid = platform
            .spawn(
                SpawnRequest {
                    task_id: "bad-tail".into(),
                    command: String::new(),
                    program: Some("/bin/true".into()),
                    args: Vec::new(),
                    cwd: path_string(&base),
                    workspace: path_string(&base),
                    roots: Vec::new(),
                    output_dir: path_string(&base),
                    timeout_ms: None,
                    confine: SpawnConfine::None,
                    stdin: SpawnStdin::Null,
                    stdout: StdoutSink::Capture,
                    stderr,
                    env: Default::default(),
                    remove_env_prefixes: Vec::new(),
                },
                never_cancelled(),
            )
            .await;
        assert!(matches!(invalid, Err(HostPlatformError::Invalid(_))));
    }
    let piped = platform
        .spawn(
            SpawnRequest {
                task_id: "merge-pipe".into(),
                command: String::new(),
                program: Some("/bin/true".into()),
                args: Vec::new(),
                cwd: path_string(&base),
                workspace: path_string(&base),
                roots: Vec::new(),
                output_dir: path_string(&base),
                timeout_ms: None,
                confine: SpawnConfine::None,
                stdin: SpawnStdin::Null,
                stdout: StdoutSink::Pipe,
                stderr: StderrSink::Merge,
                env: Default::default(),
                remove_env_prefixes: Vec::new(),
            },
            never_cancelled(),
        )
        .await;
    assert!(matches!(piped, Err(HostPlatformError::Invalid(_))));
    std::fs::remove_dir_all(base).unwrap();
}

#[tokio::test]
async fn a_ready_cancellation_starts_no_process() {
    let base = std::env::temp_dir().join(unique("dim-spawn-cancel"));
    std::fs::create_dir_all(&base).unwrap();
    let platform = testing::current(ShellStatus::Unavailable {
        code: "test",
        reason: String::new(),
    });
    let cancelled: dim_agent_capabilities::host::CancelledFn =
        std::sync::Arc::new(|| Box::pin(async { Ok(()) }));
    let task_id = "cancelled".to_owned();
    let result = platform
        .spawn(
            SpawnRequest {
                task_id: task_id.clone(),
                command: String::new(),
                program: Some("/bin/sh".into()),
                args: vec!["-c".into(), "printf ran".into()],
                cwd: path_string(&base),
                workspace: path_string(&base),
                roots: Vec::new(),
                output_dir: path_string(&base),
                timeout_ms: None,
                confine: SpawnConfine::None,
                stdin: SpawnStdin::Null,
                stdout: StdoutSink::Capture,
                stderr: StderrSink::Merge,
                env: Default::default(),
                remove_env_prefixes: Vec::new(),
            },
            cancelled,
        )
        .await;
    assert!(matches!(result, Err(HostPlatformError::Cancelled)));
    assert!(matches!(
        platform
            .wait(
                WaitRequest {
                    task_id,
                    timeout_ms: Some(0),
                },
                never_cancelled(),
            )
            .await,
        Err(HostPlatformError::TaskUnknown)
    ));
    assert!(!base.join("cancelled.log").exists());
    std::fs::remove_dir_all(base).unwrap();
}

#[tokio::test]
async fn a_slow_reader_frees_space_and_the_pipe_resumes() {
    let base = std::env::temp_dir().join(unique("dim-pipe-slow-release"));
    std::fs::create_dir_all(&base).unwrap();
    let platform = testing::current(ShellStatus::Unavailable {
        code: "test",
        reason: String::new(),
    });
    let task_id = "slow-release".to_owned();
    platform
        .spawn(
            SpawnRequest {
                task_id: task_id.clone(),
                command: String::new(),
                program: Some("/bin/sh".into()),
                args: vec![
                    "-c".into(),
                    "dd if=/dev/zero bs=1048576 count=2 2>/dev/null".into(),
                ],
                cwd: path_string(&base),
                workspace: path_string(&base),
                roots: Vec::new(),
                output_dir: path_string(&base),
                timeout_ms: None,
                confine: SpawnConfine::None,
                stdin: SpawnStdin::Null,
                stdout: StdoutSink::Pipe,
                stderr: StderrSink::Tail { bytes: 1024 },
                env: Default::default(),
                remove_env_prefixes: Vec::new(),
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let output = read_pipe(&platform, &task_id).await;
    assert_eq!(output.len(), 2 * 1024 * 1024);
    let terminal = platform
        .wait(
            WaitRequest {
                task_id: task_id.clone(),
                timeout_ms: None,
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    assert_eq!(terminal.status, WaitStatus::Exited);
    platform.settle(TaskRequest { task_id }).await.unwrap();
    std::fs::remove_dir_all(base).unwrap();
}

#[tokio::test]
async fn a_slow_reader_after_exit_receives_every_byte() {
    let base = std::env::temp_dir().join(unique("dim-pipe-after-exit"));
    std::fs::create_dir_all(&base).unwrap();
    let platform = testing::current(ShellStatus::Unavailable {
        code: "test",
        reason: String::new(),
    });
    let task_id = "after-exit".to_owned();
    platform
        .spawn(
            SpawnRequest {
                task_id: task_id.clone(),
                command: String::new(),
                program: Some("/bin/sh".into()),
                args: vec![
                    "-c".into(),
                    "dd if=/dev/zero bs=1048576 count=2 2>/dev/null".into(),
                ],
                cwd: path_string(&base),
                workspace: path_string(&base),
                roots: Vec::new(),
                output_dir: path_string(&base),
                timeout_ms: None,
                confine: SpawnConfine::None,
                stdin: SpawnStdin::Null,
                stdout: StdoutSink::Pipe,
                stderr: StderrSink::Tail { bytes: 1024 },
                env: Default::default(),
                remove_env_prefixes: Vec::new(),
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    let wait = platform.wait(
        WaitRequest {
            task_id: task_id.clone(),
            timeout_ms: None,
        },
        never_cancelled(),
    );
    tokio::pin!(wait);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut wait)
            .await
            .is_err(),
        "the terminal waits for the reader to drain the pipe"
    );
    let output = read_pipe(&platform, &task_id).await;
    assert_eq!(output.len(), 2 * 1024 * 1024);
    let reply = wait.await.unwrap();
    assert_eq!(reply.status, WaitStatus::Exited);
    platform.settle(TaskRequest { task_id }).await.unwrap();
    std::fs::remove_dir_all(base).unwrap();
}

#[tokio::test]
async fn an_explicit_cancel_ends_a_pipe_promptly() {
    let base = std::env::temp_dir().join(unique("dim-pipe-cancel"));
    std::fs::create_dir_all(&base).unwrap();
    let platform = testing::current(ShellStatus::Unavailable {
        code: "test",
        reason: String::new(),
    });
    let task_id = "cancel".to_owned();
    platform
        .spawn(
            SpawnRequest {
                task_id: task_id.clone(),
                command: String::new(),
                program: Some("/bin/sh".into()),
                args: vec!["-c".into(), "sleep 5".into()],
                cwd: path_string(&base),
                workspace: path_string(&base),
                roots: Vec::new(),
                output_dir: path_string(&base),
                timeout_ms: None,
                confine: SpawnConfine::None,
                stdin: SpawnStdin::Null,
                stdout: StdoutSink::Pipe,
                stderr: StderrSink::Tail { bytes: 1024 },
                env: Default::default(),
                remove_env_prefixes: Vec::new(),
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    platform
        .kill(TaskRequest {
            task_id: task_id.clone(),
        })
        .await
        .unwrap();
    let reply = tokio::time::timeout(
        Duration::from_secs(2),
        platform.wait(
            WaitRequest {
                task_id: task_id.clone(),
                timeout_ms: None,
            },
            never_cancelled(),
        ),
    )
    .await
    .expect("an explicit cancel ends promptly")
    .unwrap();
    assert_eq!(reply.status, WaitStatus::Cancelled);
    platform.settle(TaskRequest { task_id }).await.unwrap();
    std::fs::remove_dir_all(base).unwrap();
}

#[tokio::test]
async fn a_removed_path_stays_absent() {
    let base = std::env::temp_dir().join(unique("dim-path-removed"));
    std::fs::create_dir_all(&base).unwrap();
    let runtime = base.join("runtimes/fallback/bin");
    std::fs::create_dir_all(&runtime).unwrap();
    let platform = toolchain_platform(
        &[("PATH", "/usr/bin:/bin")],
        vec![InstalledToolchain {
            bin: runtime.clone(),
            root: runtime.parent().unwrap().to_path_buf(),
        }],
    );
    for (task_id, env, prefixes) in [
        ("unset", [("PATH".to_owned(), None)].into(), Vec::new()),
        ("prefix", Default::default(), vec!["PATH".to_owned()]),
    ] {
        let task_id = task_id.to_owned();
        platform
            .spawn(
                SpawnRequest {
                    task_id: task_id.clone(),
                    command: String::new(),
                    program: Some("/bin/sh".into()),
                    args: vec!["-c".into(), "env".into()],
                    cwd: path_string(&base),
                    workspace: path_string(&base),
                    roots: Vec::new(),
                    output_dir: path_string(&base),
                    timeout_ms: None,
                    confine: SpawnConfine::None,
                    stdin: SpawnStdin::Null,
                    stdout: StdoutSink::Capture,
                    stderr: StderrSink::Merge,
                    env,
                    remove_env_prefixes: prefixes,
                },
                never_cancelled(),
            )
            .await
            .unwrap();
        let reply = platform
            .wait(
                WaitRequest {
                    task_id: task_id.clone(),
                    timeout_ms: None,
                },
                never_cancelled(),
            )
            .await
            .unwrap();
        let text = reply.text.as_deref().unwrap_or_default();
        assert!(
            !text.lines().any(|line| line.starts_with("PATH=")),
            "an explicit removal leaves PATH absent: {text}"
        );
        platform.settle(TaskRequest { task_id }).await.unwrap();
    }
    std::fs::remove_dir_all(base).unwrap();
}

#[tokio::test]
async fn a_capture_reads_a_large_burst() {
    let base = std::env::temp_dir().join(unique("dim-capture-burst"));
    std::fs::create_dir_all(&base).unwrap();
    let platform = testing::current(ShellStatus::Unavailable {
        code: "test",
        reason: String::new(),
    });
    let task_id = "burst".to_owned();
    platform
        .spawn(
            SpawnRequest {
                task_id: task_id.clone(),
                command: String::new(),
                program: Some("/bin/sh".into()),
                args: vec!["-c".into(), "yes line | head -c 10000000".into()],
                cwd: path_string(&base),
                workspace: path_string(&base),
                roots: Vec::new(),
                output_dir: path_string(&base),
                timeout_ms: None,
                confine: SpawnConfine::None,
                stdin: SpawnStdin::Null,
                stdout: StdoutSink::Capture,
                stderr: StderrSink::Merge,
                env: Default::default(),
                remove_env_prefixes: Vec::new(),
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    let reply = platform
        .wait(
            WaitRequest {
                task_id: task_id.clone(),
                timeout_ms: None,
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    assert_eq!(reply.output_bytes, 10_000_000, "{reply:?}");
    let mut cursor = 0;
    let mut total = 0;
    loop {
        let page = platform
            .output(OutputRequest {
                task_id: task_id.clone(),
                cursor: Some(cursor),
                limit: Some(64 * 1024),
            })
            .await
            .unwrap();
        if page.bytes == 0 {
            break;
        }
        cursor += page.bytes;
        total += page.text.len();
    }
    assert_eq!(total, 10_000_000);
    platform.settle(TaskRequest { task_id }).await.unwrap();
    std::fs::remove_dir_all(base).unwrap();
}

#[tokio::test]
async fn a_tail_with_a_piped_stdout_does_not_wait_for_a_descendant() {
    let base = std::env::temp_dir().join(unique("dim-pipe-tail-descendant"));
    std::fs::create_dir_all(&base).unwrap();
    let platform = testing::current(ShellStatus::Unavailable {
        code: "test",
        reason: String::new(),
    });
    let task_id = "pipe-tail".to_owned();
    platform
        .spawn(
            SpawnRequest {
                task_id: task_id.clone(),
                command: String::new(),
                program: Some("/bin/sh".into()),
                args: vec!["-c".into(), "sleep 5 >/dev/null & printf out".into()],
                cwd: path_string(&base),
                workspace: path_string(&base),
                roots: Vec::new(),
                output_dir: path_string(&base),
                timeout_ms: None,
                confine: SpawnConfine::None,
                stdin: SpawnStdin::Null,
                stdout: StdoutSink::Pipe,
                stderr: StderrSink::Tail { bytes: 1024 },
                env: Default::default(),
                remove_env_prefixes: Vec::new(),
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    let output = read_pipe(&platform, &task_id).await;
    assert_eq!(output, b"out");
    let reply = tokio::time::timeout(
        Duration::from_secs(2),
        platform.wait(
            WaitRequest {
                task_id: task_id.clone(),
                timeout_ms: None,
            },
            never_cancelled(),
        ),
    )
    .await
    .expect("the stderr tail keeps the exit grace")
    .unwrap();
    assert_eq!(reply.status, WaitStatus::Exited);
    assert!(reply.output_path.is_none());
    platform.settle(TaskRequest { task_id }).await.unwrap();
    std::fs::remove_dir_all(base).unwrap();
}

#[tokio::test]
async fn an_exactly_full_first_tail_is_not_truncated() {
    let base = std::env::temp_dir().join(unique("dim-stderr-exact"));
    std::fs::create_dir_all(&base).unwrap();
    let platform = testing::current(ShellStatus::Unavailable {
        code: "test",
        reason: String::new(),
    });
    let task_id = "exact".to_owned();
    platform
        .spawn(
            SpawnRequest {
                task_id: task_id.clone(),
                command: String::new(),
                program: Some("/bin/sh".into()),
                args: vec![
                    "-c".into(),
                    "dd if=/dev/zero bs=8192 count=1 1>&2 2>/dev/null".into(),
                ],
                cwd: path_string(&base),
                workspace: path_string(&base),
                roots: Vec::new(),
                output_dir: path_string(&base),
                timeout_ms: None,
                confine: SpawnConfine::None,
                stdin: SpawnStdin::Null,
                stdout: StdoutSink::Capture,
                stderr: StderrSink::Tail { bytes: 8192 },
                env: Default::default(),
                remove_env_prefixes: Vec::new(),
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    platform
        .wait(
            WaitRequest {
                task_id: task_id.clone(),
                timeout_ms: None,
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    let tail = platform
        .stderr_tail(StderrTailRequest {
            task_id: task_id.clone(),
            limit: Some(8192),
        })
        .await
        .unwrap();
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(tail.data)
            .unwrap()
            .len(),
        8192
    );
    assert!(!tail.truncated, "nothing was dropped");
    platform.settle(TaskRequest { task_id }).await.unwrap();
    std::fs::remove_dir_all(base).unwrap();
}

#[tokio::test]
async fn a_removed_path_skips_the_shell_prelude() {
    let base = std::env::temp_dir().join(unique("dim-path-shell-removed"));
    std::fs::create_dir_all(&base).unwrap();
    let runtime = base.join("runtimes/removed/bin");
    std::fs::create_dir_all(&runtime).unwrap();
    let platform = toolchain_platform(
        &[("PATH", "/dim-test-host-path")],
        vec![InstalledToolchain {
            bin: runtime.clone(),
            root: runtime.parent().unwrap().to_path_buf(),
        }],
    );
    for (task_id, env, prefixes) in [
        (
            "shell-unset",
            [("PATH".to_owned(), None)].into(),
            Vec::new(),
        ),
        ("shell-prefix", Default::default(), vec!["PATH".to_owned()]),
    ] {
        let task_id = task_id.to_owned();
        platform
            .spawn(
                SpawnRequest {
                    task_id: task_id.clone(),
                    command: "printf '%s' \"$PATH\"".into(),
                    program: None,
                    args: Vec::new(),
                    cwd: path_string(&base),
                    workspace: path_string(&base),
                    roots: Vec::new(),
                    output_dir: path_string(&base),
                    timeout_ms: None,
                    confine: SpawnConfine::None,
                    stdin: SpawnStdin::Null,
                    stdout: StdoutSink::Capture,
                    stderr: StderrSink::Merge,
                    env,
                    remove_env_prefixes: prefixes,
                },
                never_cancelled(),
            )
            .await
            .unwrap();
        let reply = platform
            .wait(
                WaitRequest {
                    task_id: task_id.clone(),
                    timeout_ms: None,
                },
                never_cancelled(),
            )
            .await
            .unwrap();
        let text = reply.text.as_deref().unwrap_or_default();
        assert!(
            !text.contains(runtime.to_string_lossy().as_ref()),
            "the shell prelude must not add the managed runtime after removal: {text}"
        );
        assert!(
            !text.contains("/dim-test-host-path"),
            "the captured PATH and its shell prelude must be gone: {text}"
        );
        platform.settle(TaskRequest { task_id }).await.unwrap();
    }
    std::fs::remove_dir_all(base).unwrap();
}

/// A started process reads the product home the daemon serves as
/// `DIMCODE_HOME`, so `dimcode` from an `exec` command reaches this daemon
/// rather than another home ([#2242]).
///
/// [#2242]: https://github.com/arcships/dim/issues/2242
#[tokio::test]
async fn a_started_process_reads_the_product_home_as_dimcode_home() {
    let home = std::env::temp_dir().join(unique("dim-product-home"));
    std::fs::create_dir_all(&home).unwrap();
    let home = home.canonicalize().unwrap();
    let root = rutis::Ctx::root_with(tokio::runtime::Handle::current());
    let storage = root
        .plugin(dim_agent_capabilities::file_storage::FileStoragePlugin::new(vec![home.clone()]));
    (&storage).await.unwrap();
    let catalog = dim_agent_capabilities::catalog();
    let build = Default::default();
    let names = dim_agent_runtime::Names::copy(&catalog, &build);
    let _execution = root
        .provide(ExecutionSettingsHost::fixed(Default::default()))
        .unwrap();
    let _toolchain = root.provide(ToolchainSourceHost::fixed(vec![])).unwrap();
    let platform = root.plugin(
        HostPlatformPlugin::new(
            &names,
            HostPlatformConfig {
                execution: names.key().unwrap(),
                toolchain: names.key().unwrap(),
                exec_shell_file: Some((0, "exec-shell.json".into())),
                home: None,
            },
        )
        .unwrap()
        .with_product_home(Some(home.clone())),
    );
    (&platform).await.unwrap();
    let platform = root.get::<HostPlatform>().unwrap();
    platform
        .spawn(
            SpawnRequest {
                task_id: "product-home".into(),
                command: "printf '%s' \"$DIMCODE_HOME\"".into(),
                cwd: path_string(&home),
                workspace: path_string(&home),
                roots: Vec::new(),
                output_dir: path_string(&home),
                timeout_ms: Some(10_000),
                confine: SpawnConfine::Settings,
                program: None,
                args: Vec::new(),
                stdin: SpawnStdin::Null,
                stdout: StdoutSink::Capture,
                stderr: StderrSink::Merge,
                env: Default::default(),
                remove_env_prefixes: Vec::new(),
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    let reply = platform
        .wait(
            WaitRequest {
                task_id: "product-home".into(),
                timeout_ms: None,
            },
            never_cancelled(),
        )
        .await
        .unwrap();
    assert_eq!(
        reply.text.as_deref().unwrap_or_default(),
        home.to_string_lossy(),
        "the child reads the product home"
    );
    platform
        .settle(TaskRequest {
            task_id: "product-home".into(),
        })
        .await
        .unwrap();
    root.shutdown().await.unwrap();
    std::fs::remove_dir_all(&home).unwrap();
}
