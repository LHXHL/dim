pub mod input;
pub mod keyboard;
pub mod modes;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as sys;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as sys;

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub use input::{InputEvent, KeyCode, KeyEvent, Modifiers, MouseEvent, MouseKind};
pub use keyboard::KeyboardProtocol;

pub fn restore_if_held() {
    if modes::live_bits() != 0 {
        sys::restore_terminal_once();
    }
}

pub fn window_size() -> Option<(u16, u16)> {
    sys::window_size()
}
use modes::Mode;

pub fn in_tmux() -> bool {
    std::env::var_os("TMUX").is_some_and(|v| !v.is_empty())
}

fn in_multiplexer() -> bool {
    let term = std::env::var("TERM").unwrap_or_default();
    in_tmux()
        || std::env::var_os("STY").is_some_and(|v| !v.is_empty())
        || term.starts_with("screen")
        || term.starts_with("tmux")
}

fn set_title() -> io::Result<()> {
    let apple = crate::ui::title::apple_terminal();
    let mut bytes = if apple {
        Vec::new()
    } else {
        b"\x1b[22;0t".to_vec()
    };
    bytes.extend(crate::ui::title::sequence(crate::ui::title::BASE, apple));
    sys::write_all(sys::STDOUT, &bytes)?;
    modes::mark(Mode::Title);
    Ok(())
}

pub const EXIT_TERMINAL_LOST: i32 = 129;

pub(crate) const EXIT_BUDGET: Duration = Duration::from_millis(1000);

const PROBE_TIMEOUT: Duration = Duration::from_millis(250);
const FENCE_TIMEOUT: Duration = Duration::from_millis(300);
const CURSOR_REPORT_TIMEOUT: Duration = Duration::from_millis(250);
const MAX_READS_PER_POLL: usize = 16;
const ESCAPE_TIMEOUT: Duration = Duration::from_millis(30);
const REPLY_STALL: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub enum TerminalError {
    NotATerminal,
    Io(io::Error),
}

impl std::fmt::Display for TerminalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotATerminal => write!(f, "dim needs an interactive terminal"),
            Self::Io(error) => write!(f, "terminal setup failed: {error}"),
        }
    }
}

impl From<io::Error> for TerminalError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

#[derive(Debug)]
pub enum Wait {
    Event(InputEvent),
    Timeout,
    Lost,
}

struct WriteThread {
    sender: Option<mpsc::Sender<Vec<u8>>>,
    handle: Option<std::thread::JoinHandle<()>>,
    lost: Arc<AtomicBool>,
    pending: Arc<std::sync::atomic::AtomicUsize>,
}

impl WriteThread {
    fn start() -> Self {
        let (sender, receiver) = mpsc::channel::<Vec<u8>>();
        let lost = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&lost);
        let pending = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let done = Arc::clone(&pending);
        let handle = std::thread::Builder::new()
            .name("dim-terminal-writer".into())
            .spawn(move || {
                for chunk in receiver {
                    if !flag.load(Ordering::SeqCst) && sys::write_all(sys::STDOUT, &chunk).is_err()
                    {
                        flag.store(true, Ordering::SeqCst);
                    }
                    done.fetch_sub(1, Ordering::SeqCst);
                }
            })
            .expect("spawn terminal writer");
        Self {
            sender: Some(sender),
            handle: Some(handle),
            lost,
            pending,
        }
    }

    fn send(&self, bytes: Vec<u8>) -> io::Result<()> {
        if self.lost.load(Ordering::SeqCst) {
            return Err(io::Error::from(io::ErrorKind::BrokenPipe));
        }
        let Some(sender) = &self.sender else {
            return Err(io::Error::from(io::ErrorKind::BrokenPipe));
        };
        self.pending.fetch_add(1, Ordering::SeqCst);
        sender.send(bytes).map_err(|_| {
            self.pending.fetch_sub(1, Ordering::SeqCst);
            io::Error::from(io::ErrorKind::BrokenPipe)
        })
    }

    fn drain(&mut self, deadline: Option<Instant>) {
        self.sender = None;
        let Some(handle) = self.handle.take() else {
            return;
        };
        let Some(deadline) = deadline else {
            let _ = handle.join();
            return;
        };
        while !handle.is_finished() {
            if Instant::now() >= deadline {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = handle.join();
    }
}

#[cfg(test)]
struct Script {
    now: Instant,
    event_cost: Duration,
    reads: std::collections::VecDeque<(Duration, Vec<u8>)>,
}

struct TerminalInput {
    #[cfg(test)]
    script: Option<Script>,
    decoder: input::Decoder,
    last_input: Instant,
    coalesce_min_run: usize,
    queue: std::collections::VecDeque<InputEvent>,
}

impl TerminalInput {
    fn new(coalesce_min_run: usize) -> Self {
        Self {
            #[cfg(test)]
            script: None,
            decoder: input::Decoder::new(),
            last_input: Instant::now(),
            coalesce_min_run,
            queue: Default::default(),
        }
    }

    fn next_event(
        &mut self,
        timeout: Duration,
        now: impl Fn() -> Instant,
        mut read: impl FnMut(&mut [u8], Duration) -> sys::ReadOutcome,
    ) -> Wait {
        if let Some(event) = self.queue.pop_front() {
            return Wait::Event(event);
        }
        let deadline = now() + timeout;
        let mut buf = [0u8; 4096];
        for _ in 0..MAX_READS_PER_POLL {
            let pending_until = self.decoder.has_pending().then(|| {
                self.last_input
                    + if self.decoder.holds_reply() {
                        REPLY_STALL
                    } else {
                        ESCAPE_TIMEOUT
                    }
            });
            let wait = pending_until
                .unwrap_or(deadline)
                .min(deadline)
                .saturating_duration_since(now());
            match read(&mut buf, wait) {
                sys::ReadOutcome::Data(n) => self.ingest(&buf[..n], now()),
                sys::ReadOutcome::Timeout => {
                    if pending_until.is_some_and(|end| now() >= end) {
                        self.queue.extend(self.decoder.flush_timeout());
                    } else {
                        return Wait::Timeout;
                    }
                }
                sys::ReadOutcome::Closed => return Wait::Lost,
            }
            if let Some(event) = self.queue.pop_front() {
                return Wait::Event(event);
            }
            if !timeout.is_zero() && now() >= deadline {
                break;
            }
        }
        Wait::Timeout
    }

    fn ingest(&mut self, bytes: &[u8], now: Instant) {
        self.last_input = now;
        let events = self.decoder.feed(bytes);
        self.queue
            .extend(input::coalesce_paste(events, self.coalesce_min_run));
    }
}

pub struct Terminal {
    writer: WriteThread,
    input: TerminalInput,
    keyboard: KeyboardProtocol,
    mouse_requested: bool,
    background_report: Option<String>,
    clipboard: bool,
    program_status: bool,
    left: bool,
    last_size: std::cell::Cell<(u16, u16)>,
}

impl Terminal {
    #[cfg(test)]
    pub(crate) fn scripted(
        size: (u16, u16),
        event_cost: Duration,
        reads: impl IntoIterator<Item = (Duration, Vec<u8>)>,
    ) -> (Self, mpsc::Receiver<Vec<u8>>) {
        let (sender, writes) = mpsc::channel();
        let mut input = TerminalInput::new(input::COALESCE_MIN_RUN_UNIX);
        input.script = Some(Script {
            now: Instant::now(),
            event_cost,
            reads: reads.into_iter().collect(),
        });
        let terminal = Self {
            writer: WriteThread {
                sender: Some(sender),
                handle: None,
                lost: Default::default(),
                pending: Default::default(),
            },
            input,
            keyboard: KeyboardProtocol::Legacy,
            mouse_requested: true,
            background_report: None,
            clipboard: false,
            program_status: false,
            left: true,
            last_size: std::cell::Cell::new(size),
        };
        (terminal, writes)
    }

    pub(crate) fn now(&self) -> Instant {
        #[cfg(test)]
        if let Some(script) = &self.input.script {
            return script.now;
        }
        Instant::now()
    }

    pub fn enter() -> Result<Self, TerminalError> {
        if !sys::is_tty(sys::STDIN) || !sys::is_tty(sys::STDOUT) {
            return Err(TerminalError::NotATerminal);
        }
        sys::enable_raw_mode()?;
        sys::install_signal_guard();
        install_panic_hook();

        let mut terminal = Self {
            writer: WriteThread::start(),
            input: TerminalInput::new(
                if cfg!(windows) || std::env::var_os("DIM_COALESCE_PASTE").is_some() {
                    input::COALESCE_MIN_RUN
                } else {
                    input::COALESCE_MIN_RUN_UNIX
                },
            ),
            keyboard: KeyboardProtocol::Legacy,
            mouse_requested: false,
            background_report: None,
            clipboard: false,
            program_status: false,
            left: false,
            last_size: std::cell::Cell::new((80, 24)),
        };
        match terminal.negotiate_keyboard() {
            Ok(()) => {}
            Err(error) => {
                sys::restore_terminal_once();
                return Err(error.into());
            }
        }
        sys::write_all(sys::STDOUT, Mode::BracketedPaste.enable_sequence())?;
        modes::mark(Mode::BracketedPaste);
        set_title()?;
        Ok(terminal)
    }

    pub fn set_fullscreen(&mut self, on: bool) -> io::Result<()> {
        if on == modes::is_live(Mode::AltScreen) {
            return Ok(());
        }
        let mut bytes = Vec::new();
        if self.keyboard == KeyboardProtocol::Kitty {
            bytes.extend_from_slice(Mode::KittyKeyboard.restore_sequence());
        }
        if on {
            bytes.extend_from_slice(Mode::AltScreen.enable_sequence());
            bytes.extend_from_slice(Mode::Mouse.enable_sequence());
            modes::mark(Mode::AltScreen);
            modes::mark(Mode::Mouse);
        } else {
            bytes.extend_from_slice(Mode::Mouse.restore_sequence());
            bytes.extend_from_slice(Mode::AltScreen.restore_sequence());
            modes::clear(Mode::AltScreen);
        }
        self.mouse_requested = on;
        if self.keyboard == KeyboardProtocol::Kitty {
            bytes.extend_from_slice(Mode::KittyKeyboard.enable_sequence());
        }
        self.writer.send(bytes)
    }

    pub fn report_status(&mut self, report: Vec<u8>) -> io::Result<()> {
        #[cfg(test)]
        if self.input.script.is_some() {
            return Ok(());
        }
        modes::mark(Mode::Status);
        self.writer.send(report)
    }

    pub fn report_progress(&mut self, bar: &[u8]) -> io::Result<()> {
        #[cfg(test)]
        if self.input.script.is_some() {
            return Ok(());
        }
        modes::mark(Mode::Progress);
        self.writer.send(bar.to_vec())
    }

    pub fn set_mouse(&mut self, on: bool) -> io::Result<()> {
        #[cfg(test)]
        if self.input.script.is_some() {
            return Ok(());
        }
        if on == self.mouse_requested {
            return Ok(());
        }
        self.mouse_requested = on;
        if on {
            modes::mark(Mode::Mouse);
            self.writer.send(Mode::Mouse.enable_sequence().to_vec())
        } else {
            self.writer.send(Mode::Mouse.restore_sequence().to_vec())
        }
    }

    pub fn background_report(&self) -> Option<&str> {
        self.background_report.as_deref()
    }

    pub fn clipboard_protocol(&self) -> bool {
        self.clipboard
    }

    pub fn program_status(&self) -> bool {
        self.program_status
    }

    fn negotiate_keyboard(&mut self) -> io::Result<()> {
        sys::write_all(sys::STDOUT, &keyboard::probe_query())?;
        let deadline = Instant::now() + PROBE_TIMEOUT;
        let mut seen = Vec::new();
        let mut buf = [0u8; 256];
        let mut scan = keyboard::scan_probe(&seen);
        while !scan.complete {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            match sys::read_timeout(sys::STDIN, &mut buf, left) {
                sys::ReadOutcome::Data(n) => {
                    seen.extend_from_slice(&buf[..n]);
                    scan = keyboard::scan_probe(&seen);
                }
                sys::ReadOutcome::Timeout => break,
                sys::ReadOutcome::Closed => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "terminal closed",
                    ));
                }
            }
        }
        self.background_report = scan.background_report;
        self.clipboard = scan.complete && scan.clipboard;
        self.program_status = scan.complete && scan.program_status;
        let mut carry = scan.typeahead;
        carry.extend_from_slice(&scan.rest);
        if !carry.is_empty() {
            self.input.ingest(&carry, Instant::now());
        }
        if scan.complete && scan.kitty {
            sys::write_all(sys::STDOUT, Mode::KittyKeyboard.enable_sequence())?;
            modes::mark(Mode::KittyKeyboard);
            self.keyboard = KeyboardProtocol::Kitty;
            if in_multiplexer() {
                sys::write_all(sys::STDOUT, Mode::ModifyOtherKeys.enable_sequence())?;
                modes::mark(Mode::ModifyOtherKeys);
            }
        } else if scan.complete {
            sys::write_all(sys::STDOUT, Mode::ModifyOtherKeys.enable_sequence())?;
            modes::mark(Mode::ModifyOtherKeys);
            self.keyboard = KeyboardProtocol::ModifyOtherKeys;
        }
        Ok(())
    }

    pub fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        self.writer.send(bytes.to_vec())
    }

    pub fn writing(&self) -> bool {
        #[cfg(test)]
        if self.input.script.is_some() {
            return false;
        }
        self.writer.pending.load(Ordering::SeqCst) > 0
    }

    pub fn write_failed(&self) -> bool {
        self.writer.lost.load(Ordering::SeqCst)
    }

    pub fn lost(&mut self) -> i32 {
        #[cfg(test)]
        if self.input.script.is_some() {
            return EXIT_TERMINAL_LOST;
        }
        self.left = true;
        let deadline = Instant::now() + EXIT_BUDGET;
        self.writer.drain(Some(deadline));
        sys::restore_terminal_once_until(deadline);
        sys::remove_signal_guard();
        EXIT_TERMINAL_LOST
    }

    pub fn next_event(&mut self, timeout: Duration) -> Wait {
        #[cfg(test)]
        if let Some(mut script) = self.input.script.take() {
            let now = std::cell::Cell::new(script.now);
            let event = self.input.next_event(
                timeout,
                || now.get(),
                |buf, wait| {
                    let Some((delay, _)) = script.reads.front_mut() else {
                        return sys::ReadOutcome::Closed;
                    };
                    let elapsed = wait.min(*delay);
                    now.set(now.get() + elapsed);
                    *delay -= elapsed;
                    if !delay.is_zero() {
                        return sys::ReadOutcome::Timeout;
                    }
                    let (_, bytes) = script.reads.pop_front().unwrap();
                    buf[..bytes.len()].copy_from_slice(&bytes);
                    sys::ReadOutcome::Data(bytes.len())
                },
            );
            script.now = now.get();
            if matches!(event, Wait::Event(_)) {
                script.now += script.event_cost;
            }
            self.input.script = Some(script);
            return event;
        }
        self.input.next_event(timeout, Instant::now, |buf, wait| {
            sys::read_timeout(sys::STDIN, buf, wait)
        })
    }

    pub fn cursor_position(&mut self) -> Option<(u16, u16)> {
        if self.writer.send(b"\x1b[6n".to_vec()).is_err() {
            return None;
        }
        let deadline = Instant::now() + CURSOR_REPORT_TIMEOUT;
        let mut seen: Vec<u8> = Vec::new();
        let mut buf = [0u8; 256];
        let mut found = None;
        while found.is_none() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            match sys::read_timeout(sys::STDIN, &mut buf, left) {
                sys::ReadOutcome::Data(n) => {
                    seen.extend_from_slice(&buf[..n]);
                    found = take_cursor_report(&mut seen);
                }
                sys::ReadOutcome::Timeout | sys::ReadOutcome::Closed => break,
            }
        }
        if !seen.is_empty() {
            self.input.ingest(&seen, Instant::now());
        }
        found
    }

    pub fn size(&self) -> (u16, u16) {
        #[cfg(test)]
        if self.input.script.is_some() {
            return self.last_size.get();
        }
        match sys::window_size() {
            Some(size) => {
                self.last_size.set(size);
                size
            }
            None => self.last_size.get(),
        }
    }

    pub fn run_external(
        &mut self,
        command: &mut std::process::Command,
    ) -> Result<io::Result<std::process::ExitStatus>, TerminalError> {
        self.writer.drain(None);
        let fullscreen = modes::is_live(Mode::AltScreen);
        self.release_modes(Instant::now() + EXIT_BUDGET);
        let status = command
            .stdin(std::process::Stdio::inherit())
            .stdout(std::process::Stdio::inherit())
            .stderr(std::process::Stdio::inherit())
            .status();
        self.writer = WriteThread::start();
        self.retake(fullscreen)?;
        Ok(status)
    }

    fn retake(&mut self, fullscreen: bool) -> Result<(), TerminalError> {
        sys::rearm_restore_guard();
        sys::enable_raw_mode()?;
        sys::install_signal_guard();
        self.keyboard = KeyboardProtocol::Legacy;
        self.negotiate_keyboard()?;
        sys::write_all(sys::STDOUT, Mode::BracketedPaste.enable_sequence())?;
        modes::mark(Mode::BracketedPaste);
        set_title()?;
        if fullscreen {
            self.set_fullscreen(true)?;
        }
        Ok(())
    }

    pub fn leave(mut self) {
        self.left = true;
        let deadline = Instant::now() + EXIT_BUDGET;
        self.writer.drain(Some(deadline));
        self.release_modes(deadline);
    }

    fn release_modes(&mut self, deadline: Instant) {
        if modes::is_live(Mode::KittyKeyboard) {
            let mut out = Vec::new();
            out.extend_from_slice(b"\x1b[<u");
            out.extend_from_slice(keyboard::FENCE_QUERY);
            sys::write_until(sys::STDOUT, &out, deadline);
            modes::clear(Mode::KittyKeyboard);
            self.drain_until_da1(deadline);
        }
        sys::restore_terminal_once_until(deadline);
        sys::remove_signal_guard();
        modes::clear_all();
        self.mouse_requested = false;
    }

    fn drain_until_da1(&mut self, deadline: Instant) {
        let deadline = (Instant::now() + FENCE_TIMEOUT).min(deadline);
        let mut tail: Vec<u8> = Vec::new();
        let mut buf = [0u8; 1024];
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            match sys::read_timeout(sys::STDIN, &mut buf, left) {
                sys::ReadOutcome::Data(n) => {
                    tail.extend_from_slice(&buf[..n]);
                    if keyboard::da1_reply_len(&tail).is_some() {
                        return;
                    }
                    if tail.len() > 64 {
                        tail.drain(..tail.len() - 64);
                    }
                }
                sys::ReadOutcome::Timeout | sys::ReadOutcome::Closed => return,
            }
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        if !self.left {
            let deadline = Instant::now() + EXIT_BUDGET;
            self.writer.drain(Some(deadline));
            sys::restore_terminal_once_until(deadline);
            sys::remove_signal_guard();
        }
    }
}

fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        sys::restore_terminal_once();
        previous(info);
    }));
}

pub(crate) fn take_cursor_report(bytes: &mut Vec<u8>) -> Option<(u16, u16)> {
    let mut index = 0;
    while index + 5 < bytes.len() + 1 {
        if bytes.get(index) == Some(&0x1b) && bytes.get(index + 1) == Some(&b'[') {
            let mut cursor = index + 2;
            let row_start = cursor;
            while bytes.get(cursor).is_some_and(u8::is_ascii_digit) {
                cursor += 1;
            }
            if cursor > row_start && bytes.get(cursor) == Some(&b';') {
                let row = &bytes[row_start..cursor];
                cursor += 1;
                let col_start = cursor;
                while bytes.get(cursor).is_some_and(u8::is_ascii_digit) {
                    cursor += 1;
                }
                if cursor > col_start && bytes.get(cursor) == Some(&b'R') {
                    let parse = |digits: &[u8]| -> u16 {
                        std::str::from_utf8(digits)
                            .ok()
                            .and_then(|t| t.parse::<u32>().ok())
                            .map_or(1, |v| v.min(u16::MAX as u32) as u16)
                    };
                    let report = (
                        parse(row).saturating_sub(1),
                        parse(&bytes[col_start..cursor]).saturating_sub(1),
                    );
                    bytes.drain(index..=cursor);
                    return Some(report);
                }
            }
        }
        index += 1;
    }
    None
}

pub fn to_crossterm(key: KeyEvent) -> Option<crossterm::event::KeyEvent> {
    let code = match key.code {
        KeyCode::Char(c) => crossterm::event::KeyCode::Char(c),
        KeyCode::Enter => crossterm::event::KeyCode::Enter,
        KeyCode::Tab => crossterm::event::KeyCode::Tab,
        KeyCode::BackTab => crossterm::event::KeyCode::BackTab,
        KeyCode::Backspace => crossterm::event::KeyCode::Backspace,
        KeyCode::Delete => crossterm::event::KeyCode::Delete,
        KeyCode::Esc => crossterm::event::KeyCode::Esc,
        KeyCode::Up => crossterm::event::KeyCode::Up,
        KeyCode::Down => crossterm::event::KeyCode::Down,
        KeyCode::Left => crossterm::event::KeyCode::Left,
        KeyCode::Right => crossterm::event::KeyCode::Right,
        KeyCode::Home => crossterm::event::KeyCode::Home,
        KeyCode::End => crossterm::event::KeyCode::End,
        KeyCode::PageUp => crossterm::event::KeyCode::PageUp,
        KeyCode::PageDown => crossterm::event::KeyCode::PageDown,
        KeyCode::Insert => crossterm::event::KeyCode::Insert,
        KeyCode::F(n) => crossterm::event::KeyCode::F(n),
    };
    let mut modifiers = crossterm::event::KeyModifiers::NONE;
    if key.mods.contains(Modifiers::SHIFT) {
        modifiers |= crossterm::event::KeyModifiers::SHIFT;
    }
    if key.mods.contains(Modifiers::ALT) {
        modifiers |= crossterm::event::KeyModifiers::ALT;
    }
    if key.mods.contains(Modifiers::CTRL) {
        modifiers |= crossterm::event::KeyModifiers::CONTROL;
    }
    if key.mods.contains(Modifiers::SUPER) {
        modifiers |= crossterm::event::KeyModifiers::SUPER;
    }
    Some(crossterm::event::KeyEvent::new(code, modifiers))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fullscreen_wheel_poll_preserves_split_input_and_escape_deadlines() {
        let mut input = TerminalInput::new(4);
        let start = Instant::now();
        let mut poll = |ms, bytes: &[u8]| {
            let mut chunk = Some(bytes).filter(|chunk| !chunk.is_empty());
            input.next_event(
                Duration::ZERO,
                || start + Duration::from_millis(ms),
                |buf, wait| {
                    assert_eq!(wait, Duration::ZERO);
                    let Some(chunk) = chunk.take() else {
                        return sys::ReadOutcome::Timeout;
                    };
                    buf[..chunk.len()].copy_from_slice(chunk);
                    sys::ReadOutcome::Data(chunk.len())
                },
            )
        };
        assert!(matches!(
            poll(0, b"\x1b[<64;1;1M\x1b"),
            Wait::Event(InputEvent::Mouse(_))
        ));
        assert!(matches!(poll(4, b""), Wait::Timeout));
        assert!(matches!(poll(8, b"[<65;"), Wait::Timeout));
        assert!(matches!(
            poll(12, b"2;3M"),
            Wait::Event(InputEvent::Mouse(MouseEvent {
                kind: MouseKind::WheelDown,
                column: 1,
                row: 2
            }))
        ));
        assert!(matches!(poll(13, b"\x1b[200~abc"), Wait::Timeout));
        assert!(
            matches!(poll(90, b"def\x1b[201~text\x1b"), Wait::Event(InputEvent::Paste(text)) if text == "abcdef")
        );
        assert!(matches!(poll(90, b""), Wait::Event(InputEvent::Paste(text)) if text == "text"));
        assert!(matches!(poll(119, b""), Wait::Timeout));
        assert!(matches!(
            poll(120, b""),
            Wait::Event(InputEvent::Key(KeyEvent {
                code: KeyCode::Esc,
                ..
            }))
        ));
    }

    #[test]
    fn cursor_report_is_taken_out_of_the_stream() {
        let mut bytes = b"ab\x1b[12;7Rcd".to_vec();
        assert_eq!(take_cursor_report(&mut bytes), Some((11, 6)));
        assert_eq!(bytes, b"abcd");
        let mut none = b"\x1b[?62c".to_vec();
        assert_eq!(take_cursor_report(&mut none), None);
        assert_eq!(none, b"\x1b[?62c");
    }
}
