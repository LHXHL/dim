#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyCode {
    Char(char),
    Enter,
    Tab,
    BackTab,
    Backspace,
    Delete,
    Esc,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    F(u8),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modifiers(pub u8);

impl Modifiers {
    pub const NONE: Self = Self(0);
    pub const SHIFT: Self = Self(1);
    pub const ALT: Self = Self(2);
    pub const CTRL: Self = Self(4);
    pub const SUPER: Self = Self(8);

    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0 && other.0 != 0
    }

    fn from_wire(value: u32) -> Self {
        Self((value.saturating_sub(1) & 0x0f) as u8)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyEvent {
    pub code: KeyCode,
    pub mods: Modifiers,
}

impl KeyEvent {
    pub const fn new(code: KeyCode, mods: Modifiers) -> Self {
        Self { code, mods }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputEvent {
    Key(KeyEvent),
    Paste(String),
    Mouse(MouseEvent),
    Clipboard(crate::media::clipboard::terminal::Reply),
    Submit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseKind {
    Press,
    Drag,
    Move,
    Release,
    WheelUp,
    WheelDown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MouseEvent {
    pub kind: MouseKind,
    pub column: u16,
    pub row: u16,
}

impl MouseEvent {
    pub fn is_wheel(self) -> bool {
        matches!(self.kind, MouseKind::WheelUp | MouseKind::WheelDown)
    }
}

const MAX_PENDING_ESCAPE_BYTES: usize = 64 * 1024;
const MAX_PASTE_BYTES: usize = 16 * 1024 * 1024;

const PASTE_END: &[u8] = b"\x1b[201~";

#[derive(Debug, Default)]
enum PasteState {
    #[default]
    Inactive,
    Buffering(Vec<u8>),
    DiscardingUntilEnd(Vec<u8>),
}

#[derive(Debug, Default)]
pub struct Decoder {
    pending: Vec<u8>,
    paste: PasteState,
}

impl Decoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty() && matches!(self.paste, PasteState::Inactive)
    }

    pub fn holds_reply(&self) -> bool {
        const START: &[u8] = b"\x1b]5522;";
        self.pending.len() > 2
            && (self.pending.starts_with(START) || START.starts_with(&self.pending))
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Vec<InputEvent> {
        let mut events = Vec::new();
        match &mut self.paste {
            PasteState::Inactive => {}
            PasteState::DiscardingUntilEnd(paste) => {
                paste.extend_from_slice(bytes);
                if let Some(end) = find(paste, PASTE_END) {
                    let tail = paste.split_off(end + PASTE_END.len());
                    self.paste = PasteState::Inactive;
                    self.pending = tail;
                    self.drain(&mut events);
                } else {
                    let keep = PASTE_END.len() - 1;
                    if paste.len() > keep {
                        paste.drain(..paste.len() - keep);
                    }
                }
                return events;
            }
            PasteState::Buffering(paste) => {
                paste.extend_from_slice(bytes);
                if let Some(end) = find(paste, PASTE_END) {
                    let tail = paste.split_off(end + PASTE_END.len());
                    paste.truncate(end);
                    let text = String::from_utf8_lossy(paste)
                        .replace("\r\n", "\n")
                        .replace('\r', "\n");
                    self.paste = PasteState::Inactive;
                    events.push(InputEvent::Paste(text));
                    self.pending = tail;
                    self.drain(&mut events);
                } else if paste.len() > MAX_PASTE_BYTES {
                    let text = String::from_utf8_lossy(paste)
                        .replace("\r\n", "\n")
                        .replace('\r', "\n");
                    events.push(InputEvent::Paste(text));
                    let keep = PASTE_END.len() - 1;
                    let mut tail = std::mem::take(paste);
                    tail.drain(..tail.len() - keep);
                    self.paste = PasteState::DiscardingUntilEnd(tail);
                }
                return events;
            }
        }
        self.pending.extend_from_slice(bytes);
        self.drain(&mut events);
        events
    }

    pub fn flush_timeout(&mut self) -> Vec<InputEvent> {
        let pending = std::mem::take(&mut self.pending);
        match pending.as_slice() {
            [0x1b] => vec![InputEvent::Key(KeyEvent::new(
                KeyCode::Esc,
                Modifiers::NONE,
            ))],
            [0x1b, rest @ ..]
                if !rest.starts_with(b"[")
                    && !rest.starts_with(b"O")
                    && !rest.starts_with(b"P")
                    && !rest.starts_with(b"]") =>
            {
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn drain(&mut self, events: &mut Vec<InputEvent>) {
        loop {
            if self.pending.is_empty() {
                return;
            }
            match parse_one(&self.pending) {
                Parse::Incomplete => {
                    if self.pending.len() > MAX_PENDING_ESCAPE_BYTES {
                        self.pending.clear();
                    }
                    return;
                }
                Parse::Consumed(len, outcome) => {
                    self.pending.drain(..len);
                    match outcome {
                        Outcome::Key(key) => events.push(InputEvent::Key(key)),
                        Outcome::Mouse(mouse) => events.push(InputEvent::Mouse(mouse)),
                        Outcome::Clipboard(reply) => events.push(InputEvent::Clipboard(reply)),
                        Outcome::Ignored => {}
                        Outcome::PasteStart => {
                            let rest = std::mem::take(&mut self.pending);
                            self.paste = PasteState::Buffering(Vec::new());
                            events.extend(self.feed(&rest));
                            return;
                        }
                    }
                }
            }
        }
    }
}

pub const COALESCE_MIN_RUN: usize = 8;
pub const COALESCE_MIN_RUN_UNIX: usize = 64;

pub fn coalesce_paste(events: Vec<InputEvent>, min_run: usize) -> Vec<InputEvent> {
    fn plain(event: &InputEvent) -> Option<char> {
        match event {
            InputEvent::Key(key) if key.mods.0 & !Modifiers::SHIFT.0 == 0 => match key.code {
                KeyCode::Char(c) => Some(c),
                KeyCode::Enter => Some('\n'),
                KeyCode::Tab => Some('\t'),
                _ => None,
            },
            _ => None,
        }
    }
    let mut out = Vec::with_capacity(events.len());
    let mut run = String::new();
    let mut run_events: Vec<InputEvent> = Vec::new();
    let flush = |out: &mut Vec<InputEvent>, run: &mut String, run_events: &mut Vec<InputEvent>| {
        if run_events.len() >= min_run {
            out.push(InputEvent::Paste(std::mem::take(run)));
            run_events.clear();
        } else {
            out.append(run_events);
            run.clear();
        }
    };
    for event in events {
        match plain(&event) {
            Some(c) => {
                run.push(c);
                run_events.push(event);
            }
            None => {
                flush(&mut out, &mut run, &mut run_events);
                out.push(event);
            }
        }
    }
    flush(&mut out, &mut run, &mut run_events);
    out
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

enum Parse {
    Incomplete,
    Consumed(usize, Outcome),
}

enum Outcome {
    Key(KeyEvent),
    Mouse(MouseEvent),
    Clipboard(crate::media::clipboard::terminal::Reply),
    Ignored,
    PasteStart,
}

fn key(code: KeyCode, mods: Modifiers) -> Outcome {
    Outcome::Key(KeyEvent::new(code, mods))
}

fn parse_one(buf: &[u8]) -> Parse {
    match buf[0] {
        0x1b => parse_escape(buf),
        0x0d => Parse::Consumed(1, key(KeyCode::Enter, Modifiers::NONE)),
        0x09 => Parse::Consumed(1, key(KeyCode::Tab, Modifiers::NONE)),
        0x7f | 0x08 => Parse::Consumed(1, key(KeyCode::Backspace, Modifiers::NONE)),
        0x00 => Parse::Consumed(1, key(KeyCode::Char(' '), Modifiers::CTRL)),
        byte @ 0x01..=0x1a => {
            let letter = (b'a' + byte - 1) as char;
            Parse::Consumed(1, key(KeyCode::Char(letter), Modifiers::CTRL))
        }
        byte @ 0x1c..=0x1f => {
            let c = b"\\]^_"[(byte - 0x1c) as usize] as char;
            Parse::Consumed(1, key(KeyCode::Char(c), Modifiers::CTRL))
        }
        _ => match decode_char(buf) {
            Some((c, len)) => Parse::Consumed(len, key(KeyCode::Char(c), Modifiers::NONE)),
            None if utf8_needs_more(buf) => Parse::Incomplete,
            None => Parse::Consumed(1, Outcome::Ignored),
        },
    }
}

fn decode_char(buf: &[u8]) -> Option<(char, usize)> {
    let need = match buf[0] {
        0x20..=0x7e => 1,
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => return None,
    };
    let chunk = buf.get(..need)?;
    let text = std::str::from_utf8(chunk).ok()?;
    text.chars().next().map(|c| (c, need))
}

fn utf8_needs_more(buf: &[u8]) -> bool {
    let need = match buf[0] {
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => return false,
    };
    buf.len() < need && buf[1..].iter().all(|b| b & 0xc0 == 0x80)
}

fn parse_escape(buf: &[u8]) -> Parse {
    let Some(&second) = buf.get(1) else {
        return Parse::Incomplete;
    };
    match second {
        b'[' => parse_csi(buf),
        b'O' => match buf.get(2) {
            None => Parse::Incomplete,
            Some(&final_byte) => {
                let code = match final_byte {
                    b'A' => Some(KeyCode::Up),
                    b'B' => Some(KeyCode::Down),
                    b'C' => Some(KeyCode::Right),
                    b'D' => Some(KeyCode::Left),
                    b'H' => Some(KeyCode::Home),
                    b'F' => Some(KeyCode::End),
                    b'P'..=b'S' => Some(KeyCode::F(final_byte - b'P' + 1)),
                    _ => None,
                };
                match code {
                    Some(code) => Parse::Consumed(3, key(code, Modifiers::NONE)),
                    None => Parse::Consumed(3, Outcome::Ignored),
                }
            }
        },
        b'P' | b']' | b'_' | b'^' | b'X' => match string_terminator(&buf[2..]) {
            Some(len) => {
                let terminator = if buf[1 + len] == 0x07 { 1 } else { 2 };
                let reply = (second == b']')
                    .then(|| {
                        crate::media::clipboard::terminal::parse(&buf[2..2 + len - terminator])
                    })
                    .flatten();
                Parse::Consumed(2 + len, reply.map_or(Outcome::Ignored, Outcome::Clipboard))
            }
            None => Parse::Incomplete,
        },
        0x1b => Parse::Consumed(1, key(KeyCode::Esc, Modifiers::NONE)),
        _ => match parse_one(&buf[1..]) {
            Parse::Incomplete => Parse::Incomplete,
            Parse::Consumed(len, Outcome::Key(mut event)) => {
                event.mods.0 |= Modifiers::ALT.0;
                Parse::Consumed(1 + len, Outcome::Key(event))
            }
            Parse::Consumed(len, other) => Parse::Consumed(1 + len, other),
        },
    }
}

fn string_terminator(body: &[u8]) -> Option<usize> {
    for (index, &byte) in body.iter().enumerate() {
        if byte == 0x07 {
            return Some(index + 1);
        }
        if byte == 0x1b && body.get(index + 1) == Some(&b'\\') {
            return Some(index + 2);
        }
    }
    None
}

fn parse_csi(buf: &[u8]) -> Parse {
    let mut index = 2;
    while index < buf.len() && (0x30..=0x3f).contains(&buf[index]) {
        index += 1;
    }
    let params_end = index;
    while index < buf.len() && (0x20..=0x2f).contains(&buf[index]) {
        index += 1;
    }
    let Some(&final_byte) = buf.get(index) else {
        return Parse::Incomplete;
    };
    if !(0x40..=0x7e).contains(&final_byte) {
        return Parse::Consumed(2, Outcome::Ignored);
    }
    let len = index + 1;
    let params = std::str::from_utf8(&buf[2..params_end]).unwrap_or("");
    Parse::Consumed(len, csi_outcome(params, final_byte))
}

fn numbers(params: &str) -> Vec<Vec<u32>> {
    params
        .split(';')
        .map(|group| {
            group
                .split(':')
                .map(|n| n.parse::<u32>().unwrap_or(0))
                .collect()
        })
        .collect()
}

fn csi_outcome(params: &str, final_byte: u8) -> Outcome {
    if let Some(sgr) = params.strip_prefix('<') {
        return mouse(sgr, final_byte);
    }
    if params.starts_with('?') || params.starts_with('>') || params.starts_with('=') {
        return Outcome::Ignored;
    }
    let groups = numbers(params);
    let first = groups.first().and_then(|g| g.first()).copied().unwrap_or(0);
    let mods_of = |index: usize| {
        groups
            .get(index)
            .and_then(|g| g.first())
            .copied()
            .map(Modifiers::from_wire)
            .unwrap_or(Modifiers::NONE)
    };
    match final_byte {
        b'A' => key(KeyCode::Up, mods_of(1)),
        b'B' => key(KeyCode::Down, mods_of(1)),
        b'C' => key(KeyCode::Right, mods_of(1)),
        b'D' => key(KeyCode::Left, mods_of(1)),
        b'H' => key(KeyCode::Home, mods_of(1)),
        b'F' => key(KeyCode::End, mods_of(1)),
        b'Z' => key(KeyCode::BackTab, Modifiers::SHIFT),
        b'P' | b'Q' | b'S' => key(
            KeyCode::F(match final_byte {
                b'P' => 1,
                b'Q' => 2,
                _ => 4,
            }),
            mods_of(1),
        ),
        b'R' if groups.len() == 2 && first == 1 => key(KeyCode::F(3), mods_of(1)),
        b'~' => tilde(first, &groups, mods_of(1)),
        b'u' => kitty(&groups),
        _ => Outcome::Ignored,
    }
}

fn mouse(params: &str, final_byte: u8) -> Outcome {
    let mut fields = params.split(';').map(|n| n.parse::<u32>().ok());
    let (Some(Some(button)), Some(Some(column)), Some(Some(row))) =
        (fields.next(), fields.next(), fields.next())
    else {
        return Outcome::Ignored;
    };
    let code = button & !(4 | 8 | 16);
    let kind = match (code, final_byte) {
        (64, b'M') => MouseKind::WheelUp,
        (65, b'M') => MouseKind::WheelDown,
        (0, b'M') => MouseKind::Press,
        (32, b'M') => MouseKind::Drag,
        (35, b'M') => MouseKind::Move,
        (0, b'm') => MouseKind::Release,
        _ => return Outcome::Ignored,
    };
    let cell = |n: u32| n.saturating_sub(1).min(u16::MAX as u32) as u16;
    Outcome::Mouse(MouseEvent {
        kind,
        column: cell(column),
        row: cell(row),
    })
}

fn tilde(first: u32, groups: &[Vec<u32>], mods: Modifiers) -> Outcome {
    match first {
        200 => Outcome::PasteStart,
        201 => Outcome::Ignored,
        1 | 7 => key(KeyCode::Home, mods),
        2 => key(KeyCode::Insert, mods),
        3 => key(KeyCode::Delete, mods),
        4 | 8 => key(KeyCode::End, mods),
        5 => key(KeyCode::PageUp, mods),
        6 => key(KeyCode::PageDown, mods),
        11..=15 => key(KeyCode::F((first - 10) as u8), mods),
        17..=21 => key(KeyCode::F((first - 11) as u8), mods),
        23 | 24 => key(KeyCode::F((first - 12) as u8), mods),
        27 => {
            let mods = groups
                .get(1)
                .and_then(|g| g.first())
                .copied()
                .map(Modifiers::from_wire)
                .unwrap_or(Modifiers::NONE);
            let code = groups.get(2).and_then(|g| g.first()).copied().unwrap_or(0);
            unicode_key(code, mods)
        }
        _ => Outcome::Ignored,
    }
}

fn kitty(groups: &[Vec<u32>]) -> Outcome {
    let code = groups.first().and_then(|g| g.first()).copied().unwrap_or(0);
    let mod_group = groups.get(1);
    let mods = mod_group
        .and_then(|g| g.first())
        .copied()
        .map(Modifiers::from_wire)
        .unwrap_or(Modifiers::NONE);
    let event = mod_group.and_then(|g| g.get(1)).copied().unwrap_or(1);
    if event == 3 {
        return Outcome::Ignored;
    }
    match code {
        57348 | 57425 => key(KeyCode::Insert, mods),
        57349 | 57426 => key(KeyCode::Delete, mods),
        57350 | 57417 => key(KeyCode::Left, mods),
        57351 | 57418 => key(KeyCode::Right, mods),
        57352 | 57419 => key(KeyCode::Up, mods),
        57353 | 57420 => key(KeyCode::Down, mods),
        57354 | 57421 => key(KeyCode::PageUp, mods),
        57355 | 57422 => key(KeyCode::PageDown, mods),
        57356 | 57423 => key(KeyCode::Home, mods),
        57357 | 57424 => key(KeyCode::End, mods),
        57376..=57398 => key(KeyCode::F((code - 57376 + 13) as u8), mods),
        57399..=57408 => key(KeyCode::Char((b'0' + (code - 57399) as u8) as char), mods),
        57409 => key(KeyCode::Char('.'), mods),
        57410 => key(KeyCode::Char('/'), mods),
        57411 => key(KeyCode::Char('*'), mods),
        57412 => key(KeyCode::Char('-'), mods),
        57413 => key(KeyCode::Char('+'), mods),
        57414 => key(KeyCode::Enter, mods),
        57415 => key(KeyCode::Char('='), mods),
        57344..=63743 => Outcome::Ignored,
        _ => unicode_key(code, mods),
    }
}

fn unicode_key(code: u32, mods: Modifiers) -> Outcome {
    match code {
        13 => key(KeyCode::Enter, mods),
        9 => key(KeyCode::Tab, mods),
        27 => key(KeyCode::Esc, mods),
        127 | 8 => key(KeyCode::Backspace, mods),
        0 => Outcome::Ignored,
        _ => match char::from_u32(code) {
            Some(c) if !c.is_control() => key(KeyCode::Char(c), mods),
            _ => Outcome::Ignored,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(events: Vec<InputEvent>) -> Vec<(KeyCode, u8)> {
        events
            .into_iter()
            .map(|event| match event {
                InputEvent::Key(k) => (k.code, k.mods.0),
                other => panic!("unexpected {other:?}"),
            })
            .collect()
    }

    #[test]
    fn plain_text_and_controls() {
        let mut d = Decoder::new();
        assert_eq!(
            keys(d.feed(b"a\x03\r")),
            vec![
                (KeyCode::Char('a'), 0),
                (KeyCode::Char('c'), Modifiers::CTRL.0),
                (KeyCode::Enter, 0)
            ]
        );
    }

    #[test]
    fn sgr_mouse_reports_become_mouse_events() {
        let mut d = Decoder::new();
        let events = d.feed(b"\x1b[<64;3;5M\x1b[<0;10;2M\x1b[<32;11;2M\x1b[<0;12;2m\x1b[<2;1;1M\x1b[<4;10;2M\x1b[<8;10;2M\x1b[<16;10;2M\x1b[<48;11;2M\x1b[<80;3;5M");
        let kinds: Vec<_> = events
            .into_iter()
            .map(|event| match event {
                InputEvent::Mouse(m) => (m.kind, m.column, m.row),
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        assert_eq!(
            kinds,
            vec![
                (MouseKind::WheelUp, 2, 4),
                (MouseKind::Press, 9, 1),
                (MouseKind::Drag, 10, 1),
                (MouseKind::Release, 11, 1),
                (MouseKind::Press, 9, 1),
                (MouseKind::Press, 9, 1),
                (MouseKind::Press, 9, 1),
                (MouseKind::Drag, 10, 1),
                (MouseKind::WheelUp, 2, 4),
            ]
        );
    }

    #[test]
    fn split_csi_is_reassembled() {
        let mut d = Decoder::new();
        assert!(d.feed(b"\x1b[1;").is_empty());
        assert!(d.has_pending());
        assert_eq!(keys(d.feed(b"5A")), vec![(KeyCode::Up, Modifiers::CTRL.0)]);
    }

    #[test]
    fn free_mouse_motion_is_reassembled_and_modifiers_do_not_change_it() {
        let mut d = Decoder::new();
        assert!(d.feed(b"\x1b[<35;10;").is_empty());
        assert_eq!(
            d.feed(b"2M\x1b[<63;10;2M"),
            vec![
                InputEvent::Mouse(MouseEvent {
                    kind: MouseKind::Move,
                    column: 9,
                    row: 1,
                });
                2
            ]
        );
        assert!(d.feed(b"\x1b[<33;10;2M\x1b[<34;10;2M").is_empty());
    }

    #[test]
    fn split_utf8_is_reassembled() {
        let mut d = Decoder::new();
        let bytes = "中".as_bytes();
        assert!(d.feed(&bytes[..1]).is_empty());
        assert_eq!(keys(d.feed(&bytes[1..])), vec![(KeyCode::Char('中'), 0)]);
    }

    #[test]
    fn terminal_replies_never_become_keys() {
        let mut d = Decoder::new();
        let replies =
            b"\x1b[?5u\x1b[?62;4c\x1b[>1;10;0c\x1bP>|WezTerm 2024\x1b\\\x1b[I\x1b[12;40Rx";
        assert_eq!(keys(d.feed(replies)), vec![(KeyCode::Char('x'), 0)]);
    }

    #[test]
    fn a_clipboard_reply_split_across_reads_waits_and_never_becomes_keys() {
        let reply = b"\x1b]5522;type=read:status=DATA:mime=Lg==;aW1hZ2UvcG5n\x1b\\x";
        for split in [4, 9, 30] {
            let mut d = Decoder::new();
            assert!(d.feed(&reply[..split]).is_empty());
            assert!(
                d.holds_reply(),
                "{split}: the lone-Esc timeout would cut it"
            );
            let events = d.feed(&reply[split..]);
            assert!(
                matches!(&events[..], [InputEvent::Clipboard(_), InputEvent::Key(key)] if key.code == KeyCode::Char('x')),
                "{split}: {events:?}"
            );
        }
        let mut d = Decoder::new();
        assert!(d.feed(b"\x1b]").is_empty());
        assert!(
            d.has_pending() && !d.holds_reply(),
            "Alt+] still times out as before"
        );

        let mut d = Decoder::new();
        assert!(d.feed(&reply[..30]).is_empty());
        assert!(d.flush_timeout().is_empty(), "a stalled reply is dropped");
        assert_eq!(keys(d.feed(b"a")), vec![(KeyCode::Char('a'), 0)]);

        let mut d = Decoder::new();
        let events = d.feed(b"\x1b]5522;type=read:status=DONE:id=dim-1\x07");
        assert!(
            matches!(&events[..], [InputEvent::Clipboard(reply)] if reply.id.as_deref() == Some("dim-1")),
            "a BEL-terminated reply ending the read: {events:?}"
        );
    }

    #[test]
    fn kitty_press_repeat_and_release() {
        let mut d = Decoder::new();
        let events = d.feed(b"\x1b[99;5u\x1b[99;5:3u\x1b[100;5:1u");
        assert_eq!(
            keys(events),
            vec![
                (KeyCode::Char('c'), Modifiers::CTRL.0),
                (KeyCode::Char('d'), Modifiers::CTRL.0)
            ]
        );
    }

    #[test]
    fn keypad_codes_print_the_key_they_represent() {
        let mut d = Decoder::new();
        assert_eq!(
            keys(d.feed(
                b"\x1b[57399;1u\x1b[57400;1u\x1b[57401;1u\x1b[57402;1u\x1b[57403;1u\x1b[57404;129u\x1b[57405;1u\x1b[57406;1u\x1b[57407;1u\x1b[57408;1u"
            )),
            (b'0'..=b'9')
                .map(|digit| (KeyCode::Char(digit as char), 0))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            keys(d.feed(
                b"\x1b[57409;1u\x1b[57410;1u\x1b[57411;1u\x1b[57412;1u\x1b[57413;129u\x1b[57415;1u\x1b[57414;1u"
            )),
            vec![
                (KeyCode::Char('.'), 0),
                (KeyCode::Char('/'), 0),
                (KeyCode::Char('*'), 0),
                (KeyCode::Char('-'), 0),
                (KeyCode::Char('+'), 0),
                (KeyCode::Char('='), 0),
                (KeyCode::Enter, 0),
            ]
        );
    }

    #[test]
    fn num_lock_off_keypad_codes_are_their_editing_keys() {
        let mut d = Decoder::new();
        assert_eq!(
            keys(d.feed(
                b"\x1b[57417;1u\x1b[57418;1u\x1b[57419;1u\x1b[57420;1u\x1b[57421;1u\x1b[57422;1u\x1b[57423;1u\x1b[57424;1u\x1b[57425;1u\x1b[57426;1u"
            )),
            vec![
                (KeyCode::Left, 0),
                (KeyCode::Right, 0),
                (KeyCode::Up, 0),
                (KeyCode::Down, 0),
                (KeyCode::PageUp, 0),
                (KeyCode::PageDown, 0),
                (KeyCode::Home, 0),
                (KeyCode::End, 0),
                (KeyCode::Insert, 0),
                (KeyCode::Delete, 0),
            ]
        );
    }

    #[test]
    fn keypad_keys_keep_modifiers_and_drop_release_events() {
        let mut d = Decoder::new();
        assert_eq!(
            keys(d.feed(
                b"\x1b[57413;5u\x1b[57414;5u\x1b[57399;2u\x1b[57426;5u\x1b[57400;1:3u\x1b[57400;1:2u"
            )),
            vec![
                (KeyCode::Char('+'), Modifiers::CTRL.0),
                (KeyCode::Enter, Modifiers::CTRL.0),
                (KeyCode::Char('0'), Modifiers::SHIFT.0),
                (KeyCode::Delete, Modifiers::CTRL.0),
                (KeyCode::Char('1'), 0),
            ]
        );
    }

    #[test]
    fn functional_codes_with_a_key_of_their_own_decode_to_it() {
        let mut d = Decoder::new();
        assert_eq!(
            keys(d.feed(
                b"\x1b[57348;1u\x1b[57349;1u\x1b[57350;1u\x1b[57351;1u\x1b[57352;1u\x1b[57353;1u\x1b[57354;1u\x1b[57355;1u\x1b[57356;1u\x1b[57357;1u"
            )),
            vec![
                (KeyCode::Insert, 0),
                (KeyCode::Delete, 0),
                (KeyCode::Left, 0),
                (KeyCode::Right, 0),
                (KeyCode::Up, 0),
                (KeyCode::Down, 0),
                (KeyCode::PageUp, 0),
                (KeyCode::PageDown, 0),
                (KeyCode::Home, 0),
                (KeyCode::End, 0),
            ]
        );
        assert_eq!(
            keys(d.feed(b"\x1b[57376;1u\x1b[57398;1u")),
            vec![(KeyCode::F(13), 0), (KeyCode::F(35), 0)]
        );
    }

    #[test]
    fn remaining_functional_codes_are_dropped_and_private_use_text_still_arrives() {
        let mut d = Decoder::new();
        assert!(
            d.feed(
                b"\x1b[57360;1u\x1b[57361;1u\x1b[57416;1u\x1b[57427;1u\x1b[57428;1u\x1b[57441;1u"
            )
            .is_empty()
        );
        assert_eq!(keys(d.feed(b"a")), vec![(KeyCode::Char('a'), 0)]);

        let mut d = Decoder::new();
        assert_eq!(
            keys(d.feed("\u{e038}".as_bytes())),
            vec![(KeyCode::Char('\u{e038}'), 0)]
        );
        let mut d = Decoder::new();
        assert_eq!(
            d.feed("\x1b[200~\u{e038}\x1b[201~".as_bytes()),
            vec![InputEvent::Paste("\u{e038}".into())]
        );
        let mut d = Decoder::new();
        assert_eq!(
            keys(d.feed(b"\x1b[27;1;57400~")),
            vec![(KeyCode::Char('\u{e038}'), 0)]
        );
    }

    #[test]
    fn modify_other_keys_ctrl_letter() {
        let mut d = Decoder::new();
        assert_eq!(
            keys(d.feed(b"\x1b[27;5;99~")),
            vec![(KeyCode::Char('c'), Modifiers::CTRL.0)]
        );
    }

    #[test]
    fn ctrl_enter_decodes_as_enter_with_ctrl_under_both_encodings() {
        let mut d = Decoder::new();
        assert_eq!(
            keys(d.feed(b"\x1b[13;5u")),
            vec![(KeyCode::Enter, Modifiers::CTRL.0)]
        );
        assert_eq!(
            keys(d.feed(b"\x1b[27;5;13~")),
            vec![(KeyCode::Enter, Modifiers::CTRL.0)]
        );
        assert_eq!(keys(d.feed(b"\r")), vec![(KeyCode::Enter, 0)]);
    }

    #[test]
    fn alt_prefix_and_lone_escape() {
        let mut d = Decoder::new();
        assert_eq!(
            keys(d.feed(b"\x1bb")),
            vec![(KeyCode::Char('b'), Modifiers::ALT.0)]
        );
        assert!(d.feed(b"\x1b").is_empty());
        assert!(d.has_pending());
        assert_eq!(keys(d.flush_timeout()), vec![(KeyCode::Esc, 0)]);
    }

    #[test]
    fn bracketed_paste_across_reads_with_trailing_input() {
        let mut d = Decoder::new();
        assert!(d.feed(b"\x1b[200~line1\r\nli").is_empty());
        let events = d.feed(b"ne2\x1b[201~z");
        assert_eq!(events[0], InputEvent::Paste("line1\nline2".into()));
        assert_eq!(
            events[1],
            InputEvent::Key(KeyEvent::new(KeyCode::Char('z'), Modifiers::NONE))
        );
    }

    #[test]
    fn fast_plain_runs_become_one_paste_but_short_ones_stay_keys() {
        let mut d = Decoder::new();
        let burst = coalesce_paste(d.feed(b"line one\rline two"), COALESCE_MIN_RUN);
        assert_eq!(burst, vec![InputEvent::Paste("line one\nline two".into())]);

        let mut d = Decoder::new();
        let typed = coalesce_paste(d.feed(b"hi\r"), COALESCE_MIN_RUN);
        assert_eq!(typed.len(), 3, "a short burst is ordinary typing");

        let mut d = Decoder::new();
        let mixed = coalesce_paste(d.feed(b"abcdefghij\x03kl"), COALESCE_MIN_RUN);
        assert_eq!(mixed.len(), 4);
        assert_eq!(mixed[0], InputEvent::Paste("abcdefghij".into()));
    }

    #[test]
    fn unix_needs_a_much_longer_burst_before_it_is_a_paste() {
        let mut d = Decoder::new();
        let typed = coalesce_paste(d.feed(b"fix the bug\r"), COALESCE_MIN_RUN_UNIX);
        assert!(
            typed.iter().all(|e| matches!(e, InputEvent::Key(_))),
            "{typed:?}"
        );

        let mut d = Decoder::new();
        let pasted = format!("{}\rnext", "x".repeat(70));
        let burst = coalesce_paste(d.feed(pasted.as_bytes()), COALESCE_MIN_RUN_UNIX);
        assert!(matches!(&burst[0], InputEvent::Paste(t) if t.ends_with("\nnext")));
    }

    #[test]
    fn an_oversized_paste_is_cut_and_its_rest_never_runs_as_keys() {
        let mut d = Decoder::new();
        let mut events = d.feed(b"\x1b[200~");
        events.extend(d.feed(&vec![b'a'; MAX_PASTE_BYTES + 1]));
        events.extend(d.feed(b"\r\rrm -rf\x1b[201~x"));
        assert!(matches!(events[0], InputEvent::Paste(_)), "{events:?}");
        let keys: Vec<_> = events
            .iter()
            .filter(|e| matches!(e, InputEvent::Key(_)))
            .collect();
        assert_eq!(
            keys.len(),
            1,
            "only the key after the paste end: {events:?}"
        );
    }

    #[test]
    fn function_and_navigation_keys() {
        let mut d = Decoder::new();
        assert_eq!(
            keys(d.feed(b"\x1b[3~\x1b[5~\x1bOP\x1b[15~\x1b[Z")),
            vec![
                (KeyCode::Delete, 0),
                (KeyCode::PageUp, 0),
                (KeyCode::F(1), 0),
                (KeyCode::F(5), 0),
                (KeyCode::BackTab, Modifiers::SHIFT.0),
            ]
        );
    }
}
