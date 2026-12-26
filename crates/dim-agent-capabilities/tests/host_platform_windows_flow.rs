use base64::Engine;
use dim_agent_capabilities::execution_settings::{ExecutionSettings, Switches, prompt};
use dim_agent_capabilities::host_platform::*;
use dim_agent_types::{
    PermissionPreset,
    grant::{GrantKind, GrantMode},
};
use std::{
    ffi::OsString,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr,
    sync::Arc,
    time::Duration,
};
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_INVALID_PARAMETER, ERROR_SUCCESS, GetLastError, HLOCAL, LocalFree,
        STILL_ACTIVE,
    },
    Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
        Authorization::{
            ConvertStringSidToSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT, SetNamedSecurityInfoW,
        },
        DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetAclInformation,
        GetSecurityDescriptorControl, INHERITED_ACE, PROTECTED_DACL_SECURITY_INFORMATION,
        PSECURITY_DESCRIPTOR, PSID, SE_DACL_PROTECTED,
    },
    System::{
        SystemServices::ACCESS_ALLOWED_ACE_TYPE,
        Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    },
};

fn platform() -> HostPlatform {
    let mut facts = HostFacts::from_process(ShellStatus::Unavailable {
        code: "test",
        reason: String::new(),
    })
    .unwrap();
    facts.execution = Some(Arc::new(ExecutionSettings::fixed(Switches::default())));
    testing::platform_with(facts)
}

fn request(
    script: &str,
    timeout: Duration,
    stdout_limit: usize,
    write: &std::path::Path,
) -> ConfinedRequest {
    let executable = std::env::var_os("ComSpec")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows\System32\cmd.exe"));
    ConfinedRequest {
        program: executable.to_str().expect("ComSpec is UTF-8").to_owned(),
        args: ["/d", "/s", "/v:off", "/c", script]
            .into_iter()
            .map(OsString::from)
            .map(|arg| arg.to_str().expect("argument is UTF-8").to_owned())
            .collect(),
        read: Vec::new(),
        write: vec![write.to_str().expect("temporary path is UTF-8").to_owned()],
        env: Default::default(),
        timeout_ms: timeout.as_millis() as u64,
        output_limit: OutputLimits {
            stdout: stdout_limit,
            stderr: 1024,
        },
        services: SystemServices::None,
    }
}

fn cancelled(token: &CancellationToken) -> dim_agent_capabilities::host::CancelledFn {
    let token = token.clone();
    std::sync::Arc::new(move || {
        let token = token.clone();
        Box::pin(async move {
            token.cancelled().await;
            Ok(())
        })
    })
}

#[tokio::test]
async fn a_helper_without_a_backend_reports_no_confinement_and_keeps_every_limit() {
    let write = std::env::temp_dir().join(format!("dim-confined-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&write).unwrap();
    let platform = platform();

    let ok = platform
        .spawn_confined(
            request("echo ok", Duration::from_secs(30), 1024, &write),
            cancelled(&CancellationToken::new()),
        )
        .await
        .unwrap();
    assert_eq!(ok.status, Some(0));
    assert!(!ok.confined, "Windows cannot confine a host-owned helper");
    let stdout = base64::engine::general_purpose::STANDARD
        .decode(&ok.stdout)
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&stdout).trim(), "ok");

    let timed = platform
        .spawn_confined(
            request(
                "ping -n 61 127.0.0.1 >nul",
                Duration::from_millis(300),
                1024,
                &write,
            ),
            cancelled(&CancellationToken::new()),
        )
        .await;
    assert!(
        matches!(timed, Err(HostPlatformError::TimedOut)),
        "{:?}",
        timed.err()
    );

    let flooded = platform
        .spawn_confined(
            request(
                "for /L %i in (1,1,100000) do @echo 01234567890123456789",
                Duration::from_secs(30),
                1024,
                &write,
            ),
            cancelled(&CancellationToken::new()),
        )
        .await;
    assert!(
        matches!(
            flooded,
            Err(HostPlatformError::OutputLimit {
                stream: ConfinedStream::Stdout
            })
        ),
        "{:?}",
        flooded.err()
    );

    let cancel = CancellationToken::new();
    let cancel_task = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        cancel.cancel();
    };
    let (result, ()) = tokio::join!(
        platform.spawn_confined(
            request(
                "ping -n 61 127.0.0.1 >nul",
                Duration::from_secs(30),
                1024,
                &write,
            ),
            cancelled(&cancel),
        ),
        cancel_task,
    );
    assert!(
        matches!(result, Err(HostPlatformError::Cancelled)),
        "{:?}",
        result.err()
    );
    let _ = std::fs::remove_dir_all(&write);
}

#[tokio::test]
async fn agent_exec_filters_sentinel_and_keeps_windows_essentials() {
    let dir = std::env::temp_dir().join(format!("dim-win-env-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut facts = HostFacts::from_process(ShellStatus::Unavailable {
        code: "test",
        reason: String::new(),
    })
    .unwrap();
    for key in ["SystemRoot", "ComSpec", "PATHEXT", "USERPROFILE", "TEMP"] {
        if !facts.env.iter().any(|(k, _)| k.eq_ignore_ascii_case(key)) {
            facts
                .env
                .push((key.into(), format!("C:\\synthetic\\{key}").into()));
        }
    }
    facts
        .env
        .push(("DIM_SENTINEL_TOKEN".into(), "synthetic-win-1".into()));
    facts
        .env
        .push(("DIM_OPTIN_VAR".into(), "synthetic-win-optin".into()));
    facts.execution = Some(Arc::new(ExecutionSettings::fixed(Switches {
        sandbox: false,
        network: false,
        strict: false,
        env: vec!["DIM_OPTIN_VAR".into()],
    })));
    let platform = testing::platform_with(facts);
    let comspec =
        std::env::var("ComSpec").unwrap_or_else(|_| r"C:\Windows\System32\cmd.exe".into());
    platform
        .spawn(
            SpawnRequest {
                task_id: "win-env".into(),
                command: String::new(),
                program: Some(comspec),
                args: vec!["/d".into(), "/s".into(), "/c".into(), "set".into()],
                cwd: dir.to_string_lossy().into_owned(),
                workspace: dir.to_string_lossy().into_owned(),
                roots: Vec::new(),
                grants: Vec::new(),
                output_dir: dir.to_string_lossy().into_owned(),
                timeout_ms: Some(10_000),
                confine: SpawnConfine::Settings,
                stdin: SpawnStdin::Null,
                stdout: StdoutSink::Capture,
                stderr: StderrSink::Merge,
                env: Default::default(),
                remove_env_prefixes: Vec::new(),
            },
            cancelled(&CancellationToken::new()),
        )
        .await
        .unwrap();
    let reply = platform
        .wait(
            WaitRequest {
                task_id: "win-env".into(),
                timeout_ms: None,
            },
            cancelled(&CancellationToken::new()),
        )
        .await
        .unwrap();
    let output = reply.text.unwrap_or_default();
    assert!(!output.contains("DIM_SENTINEL_TOKEN"), "{output}");
    assert!(!output.contains("synthetic-win-1"), "{output}");
    assert!(
        output.contains("DIM_OPTIN_VAR=synthetic-win-optin"),
        "{output}"
    );
    assert!(output.contains("TERM=dumb"), "{output}");
    assert!(output.to_ascii_uppercase().contains("COMSPEC="), "{output}");
    platform
        .settle(TaskRequest {
            task_id: "win-env".into(),
        })
        .await
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

fn write_restricted_platform(product_home: &Path, switches: Switches) -> HostPlatform {
    let mut facts = HostFacts::from_process(ShellStatus::Unavailable {
        code: "test",
        reason: String::new(),
    })
    .unwrap();
    facts.execution = Some(Arc::new(ExecutionSettings::fixed(switches)));
    let platform = testing::with_product_home(testing::platform_with(facts), product_home);
    testing::with_windows_write_restricted(platform)
}

fn find_windows_exe(candidates: &[&str]) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for name in candidates {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn powershell_exe() -> String {
    if let Some(found) = find_windows_exe(&["pwsh.exe", "powershell.exe"]) {
        return found.to_string_lossy().into_owned();
    }
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    PathBuf::from(root)
        .join("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe")
        .to_string_lossy()
        .into_owned()
}

fn comspec_exe() -> String {
    std::env::var("ComSpec").unwrap_or_else(|_| r"C:\Windows\System32\cmd.exe".into())
}

async fn run_spawn(
    platform: &HostPlatform,
    task_id: &str,
    program: String,
    args: Vec<String>,
    cwd: &Path,
    workspace: &Path,
    roots: Vec<String>,
    grants: Vec<SandboxGrant>,
    output_dir: &Path,
) -> Result<WaitReply, HostPlatformError> {
    platform
        .spawn(
            SpawnRequest {
                task_id: task_id.into(),
                command: String::new(),
                program: Some(program),
                args,
                cwd: cwd.to_string_lossy().into_owned(),
                workspace: workspace.to_string_lossy().into_owned(),
                roots,
                grants,
                output_dir: output_dir.to_string_lossy().into_owned(),
                timeout_ms: Some(30_000),
                confine: SpawnConfine::Settings,
                stdin: SpawnStdin::Null,
                stdout: StdoutSink::Capture,
                stderr: StderrSink::Merge,
                env: Default::default(),
                remove_env_prefixes: Vec::new(),
            },
            cancelled(&CancellationToken::new()),
        )
        .await?;
    let reply = platform
        .wait(
            WaitRequest {
                task_id: task_id.into(),
                timeout_ms: None,
            },
            cancelled(&CancellationToken::new()),
        )
        .await?;
    platform
        .settle(TaskRequest {
            task_id: task_id.into(),
        })
        .await?;
    Ok(reply)
}

struct DaclSnapshot {
    protected: bool,
    ace_count: u32,
    inherited_count: u32,
    has_sid: bool,
}

fn inspect_dacl(path: &Path, sid_str: Option<&str>) -> DaclSnapshot {
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut dacl: *mut ACL = ptr::null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
    // SAFETY: `wide` is NUL-terminated UTF-16; `sd` is freed below with `LocalFree`.
    let code = unsafe {
        GetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut dacl,
            ptr::null_mut(),
            &mut sd,
        )
    };
    assert_eq!(code, ERROR_SUCCESS, "GetNamedSecurityInfoW failed: {code}");
    let mut control: u16 = 0;
    let mut revision: u32 = 0;
    // SAFETY: `sd` is a valid security descriptor returned by `GetNamedSecurityInfoW`.
    assert_ne!(
        unsafe { GetSecurityDescriptorControl(sd, &mut control, &mut revision) },
        0
    );
    let protected = (control & SE_DACL_PROTECTED) != 0;
    let mut info = ACL_SIZE_INFORMATION::default();
    if !dacl.is_null() {
        // SAFETY: `dacl` is a valid non-null ACL inside `sd`.
        assert_ne!(
            unsafe {
                GetAclInformation(
                    dacl,
                    (&raw mut info).cast(),
                    std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                    AclSizeInformation,
                )
            },
            0
        );
    }
    let mut target_sid: PSID = ptr::null_mut();
    if let Some(sid) = sid_str {
        let sid_wide: Vec<u16> = sid.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `sid_wide` is NUL-terminated UTF-16; `target_sid` is freed below.
        assert_ne!(
            unsafe { ConvertStringSidToSidW(sid_wide.as_ptr(), &mut target_sid) },
            0
        );
    }
    let mut inherited_count = 0;
    let mut has_sid = false;
    for index in 0..info.AceCount {
        let mut ace_ptr: *mut std::ffi::c_void = ptr::null_mut();
        // SAFETY: `index < info.AceCount` for the live ACL `dacl`.
        if unsafe { GetAce(dacl, index, &mut ace_ptr) } == 0 || ace_ptr.is_null() {
            continue;
        }
        // SAFETY: every ACE begins with `ACE_HEADER`.
        let header = unsafe { &*ace_ptr.cast::<ACE_HEADER>() };
        if header.AceFlags & INHERITED_ACE as u8 != 0 {
            inherited_count += 1;
        }
        if !target_sid.is_null() && u32::from(header.AceType) == ACCESS_ALLOWED_ACE_TYPE {
            // SAFETY: `ACCESS_ALLOWED_ACE_TYPE` matches `ACCESS_ALLOWED_ACE`.
            let ace = unsafe { &*ace_ptr.cast::<ACCESS_ALLOWED_ACE>() };
            let ace_sid = (&raw const ace.SidStart).cast_mut().cast();
            // SAFETY: both SID pointers are valid.
            if unsafe { EqualSid(ace_sid, target_sid) } != 0 {
                has_sid = true;
            }
        }
    }
    if !target_sid.is_null() {
        // SAFETY: `target_sid` was allocated by `ConvertStringSidToSidW`.
        unsafe { LocalFree(target_sid as HLOCAL) };
    }
    if !sd.is_null() {
        // SAFETY: `sd` was allocated by `GetNamedSecurityInfoW`.
        unsafe { LocalFree(sd as HLOCAL) };
    }
    DaclSnapshot {
        protected,
        ace_count: info.AceCount,
        inherited_count,
        has_sid,
    }
}

fn protect_dacl(path: &Path) {
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut dacl: *mut ACL = ptr::null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
    // SAFETY: `wide` is NUL-terminated UTF-16; `sd` is freed below with `LocalFree`.
    let code = unsafe {
        GetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut dacl,
            ptr::null_mut(),
            &mut sd,
        )
    };
    assert_eq!(code, ERROR_SUCCESS, "GetNamedSecurityInfoW failed: {code}");
    // SAFETY: `wide` and `dacl` are valid for `SetNamedSecurityInfoW`.
    let set_code = unsafe {
        SetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            dacl,
            ptr::null(),
        )
    };
    if !sd.is_null() {
        // SAFETY: `sd` was allocated by `GetNamedSecurityInfoW`.
        unsafe { LocalFree(sd as HLOCAL) };
    }
    assert_eq!(
        set_code, ERROR_SUCCESS,
        "SetNamedSecurityInfoW failed: {set_code}"
    );
}

fn process_alive(pid: u32) -> bool {
    // SAFETY: `process` handle is closed before returning.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return GetLastError() != ERROR_INVALID_PARAMETER;
        }
        let mut code = 0u32;
        let ok = GetExitCodeProcess(process, &mut code);
        CloseHandle(process);
        ok == 0 || code == STILL_ACTIVE as u32
    }
}

#[tokio::test]
async fn write_restricted_runs_cmd_powershell_and_git_via_pipe_and_conpty() {
    let base = std::env::temp_dir().join(format!("dim-win-wr-run-{}", uuid::Uuid::new_v4()));
    let home = base.join("home");
    let workspace = base.join("workspace");
    let sibling = base.join("sibling");
    let output_dir = base.join("output");
    for dir in [&home, &workspace, &sibling, &output_dir] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let platform = write_restricted_platform(
        &home,
        Switches {
            sandbox: true,
            network: true,
            strict: false,
            env: Vec::new(),
        },
    );
    assert!(
        matches!(platform.sandbox_backend(), SandboxBackend::WriteOnly { .. }),
        "{:?}",
        platform.sandbox_backend()
    );
    let roots = vec![workspace.to_string_lossy().into_owned()];

    let cmd_reply = run_spawn(
        &platform,
        "wr-cmd",
        comspec_exe(),
        vec![
            "/d".into(),
            "/s".into(),
            "/v:off".into(),
            "/c".into(),
            "echo cmd-ok & echo nul-test > nul & echo TEMP=%TEMP%".into(),
        ],
        &workspace,
        &workspace,
        roots.clone(),
        Vec::new(),
        &output_dir,
    )
    .await
    .unwrap();
    assert_eq!(cmd_reply.exit_code, Some(0), "{cmd_reply:?}");
    let cmd_text = cmd_reply.text.unwrap_or_default();
    assert!(cmd_text.contains("cmd-ok"), "{cmd_text}");
    let reported_temp = cmd_text
        .lines()
        .find_map(|line| line.trim().strip_prefix("TEMP="))
        .expect("TEMP printed")
        .trim()
        .to_owned();
    assert!(
        reported_temp.contains("dim-isolated-"),
        "expected isolated TEMP: {reported_temp}"
    );
    for _ in 0..40 {
        if !Path::new(&reported_temp).exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        !Path::new(&reported_temp).exists(),
        "isolated TEMP should be cleaned up: {reported_temp}"
    );

    let exit_259_reply = run_spawn(
        &platform,
        "wr-cmd-259",
        comspec_exe(),
        vec![
            "/d".into(),
            "/s".into(),
            "/v:off".into(),
            "/c".into(),
            "exit /b 259".into(),
        ],
        &workspace,
        &workspace,
        roots.clone(),
        Vec::new(),
        &output_dir,
    )
    .await
    .unwrap();
    assert_eq!(
        exit_259_reply.status,
        WaitStatus::Exited,
        "{exit_259_reply:?}"
    );
    assert_eq!(exit_259_reply.exit_code, Some(259), "{exit_259_reply:?}");

    let ps_reply = run_spawn(
        &platform,
        "wr-ps",
        powershell_exe(),
        vec![
            "-NoLogo".into(),
            "-NoProfile".into(),
            "-NonInteractive".into(),
            "-Command".into(),
            "Write-Output 'ps-ok'".into(),
        ],
        &workspace,
        &workspace,
        roots.clone(),
        Vec::new(),
        &output_dir,
    )
    .await
    .unwrap();
    assert_eq!(ps_reply.exit_code, Some(0), "{ps_reply:?}");
    assert!(
        ps_reply.text.unwrap_or_default().contains("ps-ok"),
        "expected ps-ok"
    );

    let git_exe = find_windows_exe(&["git.exe"])
        .expect("git.exe must be installed on the Windows CI runner")
        .to_string_lossy()
        .into_owned();
    let git_init = run_spawn(
        &platform,
        "wr-git-init",
        git_exe.clone(),
        vec!["init".into()],
        &workspace,
        &workspace,
        roots.clone(),
        Vec::new(),
        &output_dir,
    )
    .await
    .unwrap();
    assert_eq!(git_init.exit_code, Some(0), "{git_init:?}");
    let git_status = run_spawn(
        &platform,
        "wr-git-status",
        git_exe,
        vec!["status".into(), "--short".into()],
        &workspace,
        &workspace,
        roots.clone(),
        Vec::new(),
        &output_dir,
    )
    .await
    .unwrap();
    assert_eq!(git_status.exit_code, Some(0), "{git_status:?}");

    let conpty_out = workspace.join("conpty-ok.txt");
    let sibling_blocked = sibling.join("conpty-blocked.txt");
    platform
        .shell(ShellRequest {
            task_id: "wr-conpty-shell".into(),
            cwd: workspace.to_string_lossy().into_owned(),
            workspace: workspace.to_string_lossy().into_owned(),
            roots: roots.clone(),
            grants: Vec::new(),
            output_dir: output_dir.to_string_lossy().into_owned(),
            cols: 500,
            rows: 50,
            confine: SpawnConfine::Settings,
        })
        .await
        .unwrap();

    for _ in 0..100 {
        let tail = platform
            .tail(TaskRequest {
                task_id: "wr-conpty-shell".into(),
            })
            .await
            .unwrap();
        if tail.text.contains('>') {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let start_marker = "__DIM_START_11112222_33334444__";
    let end_marker = "__DIM_END_55556666_77778888__";
    let script = format!(
        "Write-Output ('__DIM_START_11112222_' + '33334444__'); \
         [System.IO.File]::WriteAllText('{}', 'from-conpty'); \
         $blocked = $false; \
         try {{ [System.IO.File]::WriteAllText('{}', 'escape') }} catch [System.UnauthorizedAccessException] {{ $blocked = $true }}; \
         Write-Output ('CONPTY_BLOCKED=' + $blocked); \
         Write-Output ('__DIM_END_55556666_' + '77778888__' + '0')\r\n",
        conpty_out.display(),
        sibling_blocked.display(),
    );
    platform
        .write(ShellWrite {
            task_id: "wr-conpty-shell".into(),
            data: base64::engine::general_purpose::STANDARD.encode(script.as_bytes()),
            command: Some(ShellCommandStart {
                task_id: "wr-conpty-cmd".into(),
                start_marker: start_marker.into(),
                end_marker: end_marker.into(),
            }),
            job: None,
        })
        .await
        .unwrap();
    let cmd_wait = platform
        .wait(
            WaitRequest {
                task_id: "wr-conpty-cmd".into(),
                timeout_ms: Some(20_000),
            },
            cancelled(&CancellationToken::new()),
        )
        .await
        .unwrap();
    let shell_tail = platform
        .tail(TaskRequest {
            task_id: "wr-conpty-shell".into(),
        })
        .await
        .ok()
        .map(|tail| tail.text)
        .unwrap_or_default();
    assert_eq!(
        cmd_wait.status,
        WaitStatus::Exited,
        "{cmd_wait:?}\nshell tail:\n{shell_tail}"
    );
    assert!(
        cmd_wait.preview.contains("CONPTY_BLOCKED=True"),
        "{cmd_wait:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&conpty_out).unwrap().trim(),
        "from-conpty"
    );
    assert!(
        !sibling_blocked.exists(),
        "ConPTY shell must not write outside workspace"
    );
    platform
        .kill(TaskRequest {
            task_id: "wr-conpty-shell".into(),
        })
        .await
        .unwrap();
    platform
        .settle(TaskRequest {
            task_id: "wr-conpty-cmd".into(),
        })
        .await
        .unwrap();
    platform
        .settle(TaskRequest {
            task_id: "wr-conpty-shell".into(),
        })
        .await
        .unwrap();

    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn write_restricted_enforces_workspace_temp_grants_and_blocks_outside_and_junctions() {
    let base = std::env::temp_dir().join(format!("dim-win-wr-acl-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&base).unwrap();
    let base_canonical = std::fs::canonicalize(&base).unwrap();
    let base = PathBuf::from(
        base_canonical
            .to_string_lossy()
            .trim_start_matches(r"\\?\")
            .to_owned(),
    );
    let home = base.join("dimcode-home");
    let workspace = base.join("workspace");
    let sibling = base.join("sibling");
    let granted_dir = base.join("granted-dir");
    let file_grant_parent = base.join("file-grant-parent");
    let output_dir = base.join("output");
    for dir in [
        &home,
        &workspace,
        &sibling,
        &granted_dir,
        &file_grant_parent,
        &output_dir,
    ] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let granted_file = file_grant_parent.join("allowed.txt");
    let ungranted_sibling_file = file_grant_parent.join("denied.txt");
    std::fs::write(&granted_file, "initial").unwrap();

    let junction = workspace.join("escape-junction");
    let mklink = std::process::Command::new(comspec_exe())
        .args(["/C", "mklink", "/J"])
        .arg(&junction)
        .arg(&sibling)
        .output()
        .unwrap();
    assert!(
        mklink.status.success(),
        "mklink /J failed: {}",
        String::from_utf8_lossy(&mklink.stderr)
    );

    let reparse_err =
        testing::ensure_write_root_ace_raw(&junction, "S-1-5-21-1-2-3-4", true).unwrap_err();
    assert_eq!(
        reparse_err.kind(),
        std::io::ErrorKind::PermissionDenied,
        "{reparse_err:?}"
    );

    let platform = write_restricted_platform(
        &home,
        Switches {
            sandbox: true,
            network: true,
            strict: false,
            env: Vec::new(),
        },
    );
    let grants = vec![
        SandboxGrant {
            path: granted_dir.to_string_lossy().into_owned(),
            kind: GrantKind::Dir,
            mode: GrantMode::Write,
        },
        SandboxGrant {
            path: granted_file.to_string_lossy().into_owned(),
            kind: GrantKind::File,
            mode: GrantMode::Write,
        },
        SandboxGrant {
            path: home.to_string_lossy().into_owned(),
            kind: GrantKind::Dir,
            mode: GrantMode::Write,
        },
    ];
    let ws_file = workspace.join("ws.txt");
    let out_file = output_dir.join("child-output.txt");
    let gd_file = granted_dir.join("gd.txt");
    let sibling_file = sibling.join("escape.txt");
    let home_file = home.join("tamper.txt");
    let junction_file = junction.join("via-junction.txt");
    let script = format!(
        "$ErrorActionPreference = 'Stop'; \
         function Check([string]$name, [scriptblock]$op) {{ \
           try {{ & $op; Write-Output ($name + '=OK') }} \
           catch {{ $ex = $_.Exception.GetBaseException(); Write-Output ($name + '=DENIED:' + $ex.GetType().Name + ':' + $ex.Message) }} \
         }}; \
         Check 'WS' {{ [System.IO.File]::WriteAllText('{}', 'ws') }}; \
         Check 'OUT' {{ [System.IO.File]::WriteAllText('{}', 'out') }}; \
         Check 'TEMP' {{ [System.IO.File]::WriteAllText((Join-Path $env:TEMP 't.txt'), 'tmp') }}; \
         Check 'GDIR' {{ [System.IO.File]::WriteAllText('{}', 'gd') }}; \
         Check 'GFILE' {{ [System.IO.File]::WriteAllText('{}', 'gf') }}; \
         Check 'GFILE_SIB' {{ [System.IO.File]::WriteAllText('{}', 'no') }}; \
         Check 'SIBLING' {{ [System.IO.File]::WriteAllText('{}', 'no') }}; \
         Check 'DIMHOME' {{ [System.IO.File]::WriteAllText('{}', 'no') }}; \
         Check 'JUNCTION' {{ [System.IO.File]::WriteAllText('{}', 'no') }}",
        ws_file.display(),
        out_file.display(),
        gd_file.display(),
        granted_file.display(),
        ungranted_sibling_file.display(),
        sibling_file.display(),
        home_file.display(),
        junction_file.display(),
    );
    let reply = run_spawn(
        &platform,
        "wr-boundaries",
        powershell_exe(),
        vec![
            "-NoLogo".into(),
            "-NoProfile".into(),
            "-NonInteractive".into(),
            "-Command".into(),
            script,
        ],
        &workspace,
        &workspace,
        vec![workspace.to_string_lossy().into_owned()],
        grants,
        &output_dir,
    )
    .await
    .unwrap();
    assert_eq!(reply.exit_code, Some(0), "{reply:?}");
    let out = reply.text.unwrap_or_default();
    assert!(out.contains("WS=OK"), "{out}");
    assert!(out.contains("OUT=OK"), "{out}");
    assert!(out.contains("TEMP=OK"), "{out}");
    assert!(out.contains("GDIR=OK"), "{out}");
    assert!(out.contains("GFILE=OK"), "{out}");
    assert!(
        out.contains("GFILE_SIB=DENIED:UnauthorizedAccessException"),
        "{out}"
    );
    assert!(
        out.contains("SIBLING=DENIED:UnauthorizedAccessException"),
        "{out}"
    );
    assert!(
        out.contains("DIMHOME=DENIED:UnauthorizedAccessException"),
        "{out}"
    );
    assert!(
        out.contains("JUNCTION=DENIED:UnauthorizedAccessException"),
        "{out}"
    );

    assert_eq!(std::fs::read_to_string(&ws_file).unwrap().trim(), "ws");
    assert_eq!(std::fs::read_to_string(&out_file).unwrap().trim(), "out");
    assert_eq!(std::fs::read_to_string(&gd_file).unwrap().trim(), "gd");
    assert_eq!(std::fs::read_to_string(&granted_file).unwrap().trim(), "gf");
    assert!(!ungranted_sibling_file.exists());
    assert!(!sibling_file.exists());
    assert!(!home_file.exists());
    assert!(!sibling.join("via-junction.txt").exists());

    let store_json =
        std::fs::read_to_string(home.join("sandbox").join("windows-cap-sids.json")).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&store_json).unwrap();
    let roots_map = parsed["roots"].as_object().unwrap();
    assert!(
        roots_map
            .values()
            .all(|v| v.as_str().is_some_and(|sid| sid.starts_with("S-1-5-21-"))),
        "{store_json}"
    );
    assert!(
        !roots_map.keys().any(|key| key.contains("dim-isolated-")),
        "ephemeral TEMP must not persist in SID store: {store_json}"
    );
    let distinct: std::collections::HashSet<&str> = roots_map
        .values()
        .filter_map(serde_json::Value::as_str)
        .collect();
    assert_eq!(
        distinct.len(),
        roots_map.len(),
        "each write root must have its own Capability SID: {store_json}"
    );

    let _ = std::fs::remove_dir(&junction);
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn write_restricted_preserves_dacl_inheritance_and_protected_flag_across_stamp_and_revoke() {
    let base = std::env::temp_dir().join(format!("dim-win-wr-dacl-{}", uuid::Uuid::new_v4()));
    let home = base.join("home");
    let inherited_dir = base.join("inherited");
    let protected_dir = base.join("protected");
    let output_dir = base.join("output");
    for dir in [&home, &inherited_dir, &protected_dir, &output_dir] {
        std::fs::create_dir_all(dir).unwrap();
    }
    protect_dacl(&protected_dir);

    let inherited_before = inspect_dacl(&inherited_dir, None);
    let protected_before = inspect_dacl(&protected_dir, None);
    assert!(
        !inherited_before.protected,
        "inherited_dir should start unprotected"
    );
    assert!(
        protected_before.protected,
        "protected_dir should start protected"
    );

    let platform = write_restricted_platform(
        &home,
        Switches {
            sandbox: true,
            network: true,
            strict: false,
            env: Vec::new(),
        },
    );
    let reply = run_spawn(
        &platform,
        "wr-dacl-run",
        powershell_exe(),
        vec![
            "-NoLogo".into(),
            "-NoProfile".into(),
            "-NonInteractive".into(),
            "-Command".into(),
            format!(
                "Set-Content -LiteralPath '{}' -Value 'a'; Set-Content -LiteralPath '{}' -Value 'b'",
                inherited_dir.join("a.txt").display(),
                protected_dir.join("b.txt").display(),
            ),
        ],
        &inherited_dir,
        &inherited_dir,
        vec![
            inherited_dir.to_string_lossy().into_owned(),
            protected_dir.to_string_lossy().into_owned(),
        ],
        Vec::new(),
        &output_dir,
    )
    .await
    .unwrap();
    assert_eq!(reply.exit_code, Some(0), "{reply:?}");

    let store_json =
        std::fs::read_to_string(home.join("sandbox").join("windows-cap-sids.json")).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&store_json).unwrap();
    let roots_map = parsed["roots"].as_object().unwrap();
    let lookup_sid = |dir: &Path| -> String {
        let target = std::fs::canonicalize(dir).unwrap();
        let needle = target
            .to_string_lossy()
            .trim_start_matches(r"\\?\")
            .to_ascii_lowercase();
        roots_map
            .get(&needle)
            .and_then(serde_json::Value::as_str)
            .unwrap_or_else(|| panic!("missing sid for {needle} in {store_json}"))
            .to_owned()
    };
    let inherited_sid = lookup_sid(&inherited_dir);
    let protected_sid = lookup_sid(&protected_dir);

    let inherited_stamped = inspect_dacl(&inherited_dir, Some(&inherited_sid));
    let protected_stamped = inspect_dacl(&protected_dir, Some(&protected_sid));
    assert!(!inherited_stamped.protected);
    assert!(protected_stamped.protected);
    assert!(inherited_stamped.has_sid);
    assert!(protected_stamped.has_sid);
    assert_eq!(
        inherited_stamped.inherited_count,
        inherited_before.inherited_count
    );
    assert!(inherited_stamped.ace_count >= inherited_before.ace_count + 1);
    assert!(protected_stamped.ace_count >= protected_before.ace_count + 1);

    assert!(testing::revoke_write_root_ace(&home, &inherited_dir).unwrap());
    assert!(testing::revoke_write_root_ace(&home, &protected_dir).unwrap());

    let inherited_after = inspect_dacl(&inherited_dir, Some(&inherited_sid));
    let protected_after = inspect_dacl(&protected_dir, Some(&protected_sid));
    assert!(!inherited_after.protected);
    assert!(protected_after.protected);
    assert!(!inherited_after.has_sid);
    assert!(!protected_after.has_sid);
    assert_eq!(inherited_after.ace_count, inherited_before.ace_count);
    assert_eq!(protected_after.ace_count, protected_before.ace_count);
    assert_eq!(
        inherited_after.inherited_count,
        inherited_before.inherited_count
    );
    testing::restricted_token_default_dacl_preserves_existing_aces().unwrap();

    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn write_restricted_refuses_network_off_and_reports_truthful_prompt_boundary() {
    let base = std::env::temp_dir().join(format!("dim-win-wr-net-{}", uuid::Uuid::new_v4()));
    let home = base.join("home");
    let workspace = base.join("workspace");
    let output_dir = base.join("output");
    for dir in [&home, &workspace, &output_dir] {
        std::fs::create_dir_all(dir).unwrap();
    }

    let net_off_switches = Switches {
        sandbox: true,
        network: false,
        strict: false,
        env: Vec::new(),
    };
    let platform_net_off = write_restricted_platform(&home, net_off_switches.clone());
    let sentinel = workspace.join("must-not-exist.txt");

    let spawn_err = match platform_net_off
        .spawn(
            SpawnRequest {
                task_id: "wr-net-off-pipe".into(),
                command: String::new(),
                program: Some(comspec_exe()),
                args: vec![
                    "/d".into(),
                    "/s".into(),
                    "/v:off".into(),
                    "/c".into(),
                    format!(r#"echo leaked > "{}""#, sentinel.display()),
                ],
                cwd: workspace.to_string_lossy().into_owned(),
                workspace: workspace.to_string_lossy().into_owned(),
                roots: vec![workspace.to_string_lossy().into_owned()],
                grants: Vec::new(),
                output_dir: output_dir.to_string_lossy().into_owned(),
                timeout_ms: Some(10_000),
                confine: SpawnConfine::Settings,
                stdin: SpawnStdin::Null,
                stdout: StdoutSink::Capture,
                stderr: StderrSink::Merge,
                env: Default::default(),
                remove_env_prefixes: Vec::new(),
            },
            cancelled(&CancellationToken::new()),
        )
        .await
    {
        Ok(_) => panic!("network=false pipe launch must fail closed"),
        Err(error) => error,
    };
    match spawn_err {
        HostPlatformError::IsolationUnavailable(reason) => {
            assert!(
                reason.contains("network-off") && reason.contains("write-only"),
                "{reason}"
            );
        }
        other => panic!("expected IsolationUnavailable, got {other:?}"),
    }
    assert!(
        !sentinel.exists(),
        "failed sandboxed launch must never retry unsandboxed"
    );

    let shell_err = match platform_net_off
        .shell(ShellRequest {
            task_id: "wr-net-off-pty".into(),
            cwd: workspace.to_string_lossy().into_owned(),
            workspace: workspace.to_string_lossy().into_owned(),
            roots: vec![workspace.to_string_lossy().into_owned()],
            grants: Vec::new(),
            output_dir: output_dir.to_string_lossy().into_owned(),
            cols: 120,
            rows: 30,
            confine: SpawnConfine::Settings,
        })
        .await
    {
        Ok(_) => panic!("network=false ConPTY launch must fail closed"),
        Err(error) => error,
    };
    assert!(
        matches!(shell_err, HostPlatformError::IsolationUnavailable(_)),
        "{shell_err:?}"
    );

    let info = platform_net_off.info().await.unwrap();
    assert!(
        matches!(info.backend, SandboxBackend::WriteOnly { .. }),
        "{:?}",
        info.backend
    );

    let refused_snapshot = prompt::snapshot_for_test(
        &net_off_switches,
        Some(&platform_net_off),
        PermissionPreset::WorkspaceWrite,
    );
    assert!(
        refused_snapshot.contains("New local commands are refused")
            && refused_snapshot.contains("network-off"),
        "{refused_snapshot}"
    );

    let net_on_switches = Switches {
        sandbox: true,
        network: true,
        strict: false,
        env: Vec::new(),
    };
    let platform_net_on = write_restricted_platform(&home, net_on_switches.clone());
    let active_snapshot = prompt::snapshot_for_test(
        &net_on_switches,
        Some(&platform_net_on),
        PermissionPreset::WorkspaceWrite,
    );
    assert!(
        active_snapshot.contains(
            "legacy Windows write-only sandbox does not mask credential stores or restrict reads"
        ),
        "{active_snapshot}"
    );
    assert!(
        active_snapshot
            .contains("kernel network-off isolation requires Windows 11 container isolation"),
        "{active_snapshot}"
    );
    assert!(active_snapshot.contains("%TEMP%"), "{active_snapshot}");
    assert!(!active_snapshot.contains("/tmp"), "{active_snapshot}");

    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn write_restricted_cancellation_terminates_descendant_tree_via_job_object() {
    let base = std::env::temp_dir().join(format!("dim-win-wr-kill-{}", uuid::Uuid::new_v4()));
    let home = base.join("home");
    let workspace = base.join("workspace");
    let output_dir = base.join("output");
    for dir in [&home, &workspace, &output_dir] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let platform = write_restricted_platform(
        &home,
        Switches {
            sandbox: true,
            network: true,
            strict: false,
            env: Vec::new(),
        },
    );
    let ps = powershell_exe();
    let script = format!(
        "$child = Start-Process -FilePath '{}' -ArgumentList '-NoLogo','-NoProfile','-NonInteractive','-Command','Start-Sleep -Seconds 60' -PassThru -WindowStyle Hidden; \
         Write-Output ('CHILD_PID=' + $child.Id); \
         [Console]::Out.Flush(); \
         Start-Sleep -Seconds 60",
        ps
    );
    platform
        .spawn(
            SpawnRequest {
                task_id: "wr-kill-tree".into(),
                command: String::new(),
                program: Some(ps),
                args: vec![
                    "-NoLogo".into(),
                    "-NoProfile".into(),
                    "-NonInteractive".into(),
                    "-Command".into(),
                    script,
                ],
                cwd: workspace.to_string_lossy().into_owned(),
                workspace: workspace.to_string_lossy().into_owned(),
                roots: vec![workspace.to_string_lossy().into_owned()],
                grants: Vec::new(),
                output_dir: output_dir.to_string_lossy().into_owned(),
                timeout_ms: Some(60_000),
                confine: SpawnConfine::Settings,
                stdin: SpawnStdin::Null,
                stdout: StdoutSink::Capture,
                stderr: StderrSink::Merge,
                env: Default::default(),
                remove_env_prefixes: Vec::new(),
            },
            cancelled(&CancellationToken::new()),
        )
        .await
        .unwrap();

    let mut child_pid = None;
    for _ in 0..100 {
        let tail = platform
            .tail(TaskRequest {
                task_id: "wr-kill-tree".into(),
            })
            .await
            .unwrap();
        if let Some(pid) = tail
            .text
            .lines()
            .find_map(|line| line.trim().strip_prefix("CHILD_PID="))
            .and_then(|value| value.trim().parse::<u32>().ok())
        {
            child_pid = Some(pid);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let child_pid = child_pid.expect("descendant PID was printed");
    assert!(process_alive(child_pid), "descendant should be running");

    platform
        .kill(TaskRequest {
            task_id: "wr-kill-tree".into(),
        })
        .await
        .unwrap();
    let reply = platform
        .wait(
            WaitRequest {
                task_id: "wr-kill-tree".into(),
                timeout_ms: Some(5_000),
            },
            cancelled(&CancellationToken::new()),
        )
        .await
        .unwrap();
    assert_eq!(reply.status, WaitStatus::Cancelled, "{reply:?}");
    for _ in 0..80 {
        if !process_alive(child_pid) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        !process_alive(child_pid),
        "descendant PID {child_pid} must be terminated with its JobObject"
    );

    platform
        .settle(TaskRequest {
            task_id: "wr-kill-tree".into(),
        })
        .await
        .unwrap();
    let _ = std::fs::remove_dir_all(&base);
}
