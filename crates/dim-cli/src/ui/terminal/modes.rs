use std::sync::atomic::{AtomicU16, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    KittyKeyboard,
    ModifyOtherKeys,
    BracketedPaste,
    CursorHidden,
    Progress,
    AltScreen,
    Mouse,
    Title,
    Status,
}

impl Mode {
    const fn bit(self) -> u16 {
        match self {
            Self::KittyKeyboard => 1,
            Self::ModifyOtherKeys => 2,
            Self::BracketedPaste => 4,
            Self::CursorHidden => 8,
            Self::Progress => 16,
            Self::AltScreen => 32,
            Self::Mouse => 64,
            Self::Title => 128,
            Self::Status => 256,
        }
    }

    pub const fn enable_sequence(self) -> &'static [u8] {
        match self {
            Self::KittyKeyboard => b"\x1b[>5u",
            Self::ModifyOtherKeys => b"\x1b[>4;2m",
            Self::BracketedPaste => b"\x1b[?2004h",
            Self::CursorHidden => b"\x1b[?25l",
            Self::Progress => b"",
            Self::AltScreen => b"\x1b[?1049h",
            Self::Mouse => b"\x1b[?1002h\x1b[?1003h\x1b[?1006h",
            Self::Title => b"",
            Self::Status => b"",
        }
    }

    pub const fn restore_sequence(self) -> &'static [u8] {
        match self {
            Self::KittyKeyboard => b"\x1b[<u",
            Self::ModifyOtherKeys => b"\x1b[>4;0m",
            Self::BracketedPaste => b"\x1b[?2004l",
            Self::CursorHidden => b"\x1b[?25h",
            Self::Progress => b"\x1b]9;4;0\x07",
            Self::AltScreen => b"\x1b[?1049l",
            Self::Mouse => b"\x1b[?1006l\x1b[?1003l\x1b[?1002l",
            Self::Title => b"\x1b]2;\x07\x1b[23;0t",
            Self::Status => b"\x1b]7501;state=clear\x1b\\",
        }
    }
}

static LIVE: AtomicU16 = AtomicU16::new(0);

pub fn mark(mode: Mode) {
    LIVE.fetch_or(mode.bit(), Ordering::SeqCst);
}

pub fn clear(mode: Mode) {
    LIVE.fetch_and(!mode.bit(), Ordering::SeqCst);
}

pub fn clear_all() {
    LIVE.store(0, Ordering::SeqCst);
}

pub fn is_live(mode: Mode) -> bool {
    LIVE.load(Ordering::SeqCst) & mode.bit() != 0
}

pub const MAX_RESTORE_LEN: usize = 128;

pub fn restore_into(live: u16, out: &mut [u8; MAX_RESTORE_LEN]) -> usize {
    let mut len = 0;
    const PREAMBLE: &[u8] = b"\x1b[?2026l\x1b[0m";
    let mut put = |bytes: &[u8], out: &mut [u8; MAX_RESTORE_LEN]| {
        out[len..len + bytes.len()].copy_from_slice(bytes);
        len += bytes.len();
    };
    put(PREAMBLE, out);
    for mode in [
        Mode::KittyKeyboard,
        Mode::ModifyOtherKeys,
        Mode::Mouse,
        Mode::Progress,
        Mode::Status,
        Mode::Title,
        Mode::AltScreen,
    ] {
        if live & mode.bit() != 0 {
            put(mode.restore_sequence(), out);
        }
    }
    put(Mode::BracketedPaste.restore_sequence(), out);
    put(Mode::CursorHidden.restore_sequence(), out);
    put(b"\r\n", out);
    len
}

pub fn live_bits() -> u16 {
    LIVE.load(Ordering::SeqCst)
}

#[cfg(test)]
pub fn live_bits_for(modes: &[Mode]) -> u16 {
    modes.iter().fold(0, |bits, mode| bits | mode.bit())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn restore(modes: &[Mode]) -> Vec<u8> {
        let mut out = [0u8; MAX_RESTORE_LEN];
        let len = restore_into(live_bits_for(modes), &mut out);
        out[..len].to_vec()
    }

    #[test]
    fn restore_always_resets_paste_and_cursor() {
        assert_eq!(
            restore(&[]),
            b"\x1b[?2026l\x1b[0m\x1b[?2004l\x1b[?25h\r\n".to_vec()
        );
    }

    #[test]
    fn keyboard_protocols_are_popped_first() {
        let bytes = restore(&[Mode::KittyKeyboard, Mode::ModifyOtherKeys, Mode::Progress]);
        assert_eq!(
            bytes,
            b"\x1b[?2026l\x1b[0m\x1b[<u\x1b[>4;0m\x1b]9;4;0\x07\x1b[?2004l\x1b[?25h\r\n".to_vec()
        );
    }

    #[test]
    fn a_program_status_record_is_cleared_only_once_reported() {
        assert!(!restore(&[]).windows(6).any(|w| w == b"]7501;"));
        assert_eq!(
            restore(&[Mode::Status]),
            b"\x1b[?2026l\x1b[0m\x1b]7501;state=clear\x1b\\\x1b[?2004l\x1b[?25h\r\n".to_vec()
        );
    }

    #[test]
    fn a_title_restore_clears_before_it_pops() {
        assert_eq!(
            restore(&[Mode::Title]),
            b"\x1b[?2026l\x1b[0m\x1b]2;\x07\x1b[23;0t\x1b[?2004l\x1b[?25h\r\n".to_vec()
        );
    }

    #[test]
    fn worst_case_fits_the_buffer() {
        let all = [
            Mode::KittyKeyboard,
            Mode::ModifyOtherKeys,
            Mode::BracketedPaste,
            Mode::CursorHidden,
            Mode::Progress,
            Mode::AltScreen,
            Mode::Mouse,
            Mode::Title,
            Mode::Status,
        ];
        assert!(restore(&all).len() <= MAX_RESTORE_LEN);
    }

    #[test]
    fn mouse_motion_is_disabled_before_leaving_the_alternate_screen() {
        assert_eq!(
            Mode::Mouse.enable_sequence(),
            b"\x1b[?1002h\x1b[?1003h\x1b[?1006h"
        );
        assert_eq!(
            restore(&[Mode::Mouse, Mode::AltScreen]),
            b"\x1b[?2026l\x1b[0m\x1b[?1006l\x1b[?1003l\x1b[?1002l\x1b[?1049l\x1b[?2004l\x1b[?25h\r\n"
        );
    }
}
