use std::io;
use std::os::fd::RawFd;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::{Duration, Instant};

use super::modes::{self, MAX_RESTORE_LEN};

pub const STDIN: RawFd = 0;
pub const STDOUT: RawFd = 1;

static ORIGINAL: OnceLock<libc::termios> = OnceLock::new();
static RAW_ON: AtomicBool = AtomicBool::new(false);
static RESTORED: AtomicBool = AtomicBool::new(false);
static STDOUT_FLAGS: AtomicI32 = AtomicI32::new(UNKNOWN_FLAGS);
const UNKNOWN_FLAGS: i32 = -1;

pub fn is_tty(fd: RawFd) -> bool {
    // SAFETY: isatty only inspects the descriptor.
    unsafe { libc::isatty(fd) == 1 }
}

pub fn enable_raw_mode() -> io::Result<()> {
    // SAFETY: zeroed termios is a valid out-parameter for tcgetattr.
    let mut current: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(STDIN, &mut current) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let _ = ORIGINAL.set(current);
    let mut raw = current;
    // SAFETY: cfmakeraw only edits the struct.
    unsafe { libc::cfmakeraw(&mut raw) };
    raw.c_oflag |= libc::OPOST;
    raw.c_cc[libc::VMIN] = 1;
    raw.c_cc[libc::VTIME] = 0;
    if unsafe { libc::tcsetattr(STDIN, libc::TCSADRAIN, &raw) } != 0 {
        return Err(io::Error::last_os_error());
    }
    RAW_ON.store(true, Ordering::SeqCst);
    Ok(())
}

pub fn disable_raw_mode() {
    if RAW_ON.swap(false, Ordering::SeqCst)
        && let Some(original) = ORIGINAL.get()
    {
        // SAFETY: restoring the exact settings read earlier.
        unsafe { libc::tcsetattr(STDIN, libc::TCSANOW, original) };
    }
}

pub fn write_all(fd: RawFd, mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        // SAFETY: pointer and length come from a live slice.
        let n = unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
        if n < 0 {
            let error = io::Error::last_os_error();
            match error.kind() {
                io::ErrorKind::Interrupted => continue,
                io::ErrorKind::WouldBlock => {
                    wait_fd(fd, libc::POLLOUT, 100);
                    continue;
                }
                _ => return Err(error),
            }
        }
        bytes = &bytes[n as usize..];
    }
    Ok(())
}

fn wait_fd(fd: RawFd, events: libc::c_short, timeout_ms: i32) -> bool {
    let mut poll = libc::pollfd {
        fd,
        events,
        revents: 0,
    };
    // SAFETY: one valid pollfd.
    let ready = unsafe { libc::poll(&mut poll, 1, timeout_ms) };
    ready > 0
}

fn millis(duration: Duration) -> i32 {
    duration.as_millis().min(i32::MAX as u128) as i32
}

pub fn write_until(fd: RawFd, mut bytes: &[u8], deadline: Instant) {
    // SAFETY: fcntl only inspects the descriptor's flags.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return;
    }
    if fd == STDOUT {
        let _ =
            STDOUT_FLAGS.compare_exchange(UNKNOWN_FLAGS, flags, Ordering::SeqCst, Ordering::SeqCst);
    }
    let restore = flags & libc::O_NONBLOCK == 0;
    if restore && unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return;
    }
    while !bytes.is_empty() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        // SAFETY: pointer and length come from a live slice.
        let n = unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
        if n > 0 {
            bytes = &bytes[n as usize..];
            continue;
        }
        if n == 0 {
            break;
        }
        let error = io::Error::last_os_error();
        match error.kind() {
            io::ErrorKind::Interrupted => continue,
            io::ErrorKind::WouldBlock => {
                wait_fd(fd, libc::POLLOUT, millis(left));
                continue;
            }
            _ => break,
        }
    }
    if restore {
        // SAFETY: putting back the flags read above.
        unsafe { libc::fcntl(fd, libc::F_SETFL, flags) };
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ReadOutcome {
    Data(usize),
    Timeout,
    Closed,
}

pub fn read_timeout(fd: RawFd, buf: &mut [u8], timeout: Duration) -> ReadOutcome {
    let millis = timeout.as_millis().min(i32::MAX as u128) as i32;
    let mut poll = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid pollfd.
    let ready = unsafe { libc::poll(&mut poll, 1, millis) };
    if ready < 0 {
        return if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            ReadOutcome::Timeout
        } else {
            ReadOutcome::Closed
        };
    }
    if ready == 0 {
        return ReadOutcome::Timeout;
    }
    if poll.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0
        && poll.revents & libc::POLLIN == 0
    {
        return ReadOutcome::Closed;
    }
    // SAFETY: buffer pointer and length come from a live slice.
    let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
    match n {
        0 => ReadOutcome::Closed,
        n if n > 0 => ReadOutcome::Data(n as usize),
        _ => match io::Error::last_os_error().kind() {
            io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock => ReadOutcome::Timeout,
            _ => ReadOutcome::Closed,
        },
    }
}

pub fn window_size() -> Option<(u16, u16)> {
    // SAFETY: zeroed winsize is a valid out-parameter.
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    let result = unsafe { libc::ioctl(STDOUT, libc::TIOCGWINSZ, &mut size) };
    (result == 0 && size.ws_col > 0 && size.ws_row > 0).then_some((size.ws_col, size.ws_row))
}

pub fn restore_terminal_once() {
    restore_terminal_once_until(Instant::now() + super::EXIT_BUDGET);
}

pub fn restore_terminal_once_until(deadline: Instant) {
    if RESTORED.swap(true, Ordering::SeqCst) {
        return;
    }
    let mut buf = [0u8; MAX_RESTORE_LEN];
    let len = modes::restore_into(modes::live_bits(), &mut buf);
    write_until(STDOUT, &buf[..len], deadline);
    disable_raw_mode();
}

pub fn rearm_restore_guard() {
    RESTORED.store(false, Ordering::SeqCst);
}

fn restore_flags() {
    let flags = STDOUT_FLAGS.load(Ordering::SeqCst);
    if flags != UNKNOWN_FLAGS {
        // SAFETY: putting back flags read from the same descriptor.
        unsafe { libc::fcntl(STDOUT, libc::F_SETFL, flags) };
    }
}

extern "C" fn on_fatal_signal(signal: libc::c_int) {
    restore_terminal_once();
    restore_flags();
    // SAFETY: raise is async-signal-safe.
    unsafe { libc::raise(signal) };
}

pub fn install_signal_guard() {
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT] {
        // SAFETY: zeroed sigaction then fully set before use.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_fatal_signal as *const () as usize;
            action.sa_flags = libc::SA_RESETHAND | libc::SA_NODEFER;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(signal, &action, std::ptr::null_mut());
        }
    }
}

pub fn remove_signal_guard() {
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT] {
        // SAFETY: restoring the default action.
        unsafe { libc::signal(signal, libc::SIG_DFL) };
    }
}
