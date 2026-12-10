use std::{
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};

const SHUTDOWN: Duration = Duration::from_secs(30);
const KILLED: Duration = Duration::from_secs(5);

pub const TEST_SERVER_MARKER: &str = "rust/daemon.test-server";

pub fn mark_test_server(home: &Path) {
    std::fs::write(home.join(TEST_SERVER_MARKER), "").expect("write the server marker");
}

fn owns_a_server(home: &Path) -> bool {
    home.join("rust/daemon.log").exists()
        || home.join("rust/daemon.sock.lock").exists()
        || home.join(TEST_SERVER_MARKER).exists()
}

pub fn stop_daemon(home: &Path) {
    if !owns_a_server(home) {
        return;
    }
    let pattern = home.to_str().expect("a test home is UTF-8");
    let mut pids = Vec::new();
    for pid in pids_naming(pattern) {
        if signal_if_naming(pid, pattern, libc::SIGTERM) {
            pids.push(pid);
        }
    }
    wait(&pids, SHUTDOWN);
    for pid in pids.iter().filter(|pid| running(**pid)) {
        signal_if_naming(*pid, pattern, libc::SIGKILL);
    }
    wait(&pids, KILLED);
}

pub fn pids_naming(pattern: &str) -> Vec<libc::pid_t> {
    let output = Command::new("ps")
        .args(["-ww", "-axo", "pid=,command="])
        .output()
        .unwrap_or_else(|error| panic!("ps -ww -axo pid=,command= failed: {error}"));
    assert!(
        output.status.success(),
        "ps -ww -axo pid=,command= failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let (pid, command) = line.trim_start().split_once(' ')?;
            if !command.contains(pattern) {
                return None;
            }
            pid.parse().ok()
        })
        .collect()
}

pub fn command_of(pid: libc::pid_t) -> Option<String> {
    let output = Command::new("ps")
        .args(["-ww", "-p", &pid.to_string(), "-o", "command="])
        .output()
        .unwrap_or_else(|error| panic!("ps -ww -p {pid} -o command= failed: {error}"));
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.trim().is_empty(),
            "ps -ww -p {pid} -o command= failed: {stderr}"
        );
        return None;
    }
    Some(
        String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_owned(),
    )
}

pub fn signal_if_naming(pid: libc::pid_t, pattern: &str, signal: libc::c_int) -> bool {
    if !command_of(pid).is_some_and(|command| command.contains(pattern)) {
        return false;
    }
    // SAFETY: the command line just read names the test's home, so this is
    // the process the listing named and a signal the test may send.
    unsafe { libc::kill(pid, signal) };
    true
}

fn running(pid: libc::pid_t) -> bool {
    unsafe { libc::kill(pid, 0) == 0 }
}

fn wait(pids: &[libc::pid_t], limit: Duration) {
    let deadline = Instant::now() + limit;
    while pids.iter().any(|pid| running(*pid)) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(25));
    }
}

pub fn remove_directory(directory: &Path) {
    for attempt in 0..2 {
        match std::fs::remove_dir_all(directory) {
            Ok(()) => return,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(error) if attempt == 1 => {
                eprintln!("could not remove {}: {error}", directory.display());
            }
            Err(_) => thread::sleep(Duration::from_millis(100)),
        }
    }
}
