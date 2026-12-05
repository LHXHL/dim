//! Copying text from the terminal UI to the operator's clipboard.
//!
//! OSC 52 reaches the clipboard of the machine the terminal runs on, also
//! over SSH; terminals without it (Apple Terminal) are covered locally on
//! macOS by `pbcopy`.

/// The OSC 52 sequence that puts `text` on the terminal's clipboard. Inside
/// tmux it is wrapped for passthrough to the outer terminal (tmux needs
/// `allow-passthrough on`), as tmux keeps a bare OSC 52 to itself.
pub fn osc52(text: &str, tmux: bool) -> Vec<u8> {
    let mut seq = b"\x1b]52;c;".to_vec();
    seq.extend_from_slice(base64(text.as_bytes()).as_bytes());
    seq.push(0x07);
    if !tmux {
        return seq;
    }
    let mut out = b"\x1bPtmux;".to_vec();
    for byte in seq {
        if byte == 0x1b {
            out.push(0x1b);
        }
        out.push(byte);
    }
    out.extend_from_slice(b"\x1b\\");
    out
}

/// macOS supplies a native writer even in terminals without OSC 52 support.
/// Over SSH the clipboard belongs to the terminal, not the remote machine.
pub fn native_writer() -> Option<std::process::Command> {
    if cfg!(target_os = "macos") && !super::terminal::native_unreachable() {
        let mut command = std::process::Command::new("pbcopy");
        command.env("LC_ALL", "en_US.UTF-8");
        Some(command)
    } else {
        None
    }
}

pub fn write_native(mut command: std::process::Command, text: &str) -> std::io::Result<()> {
    use std::{io::Write, process::Stdio};
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let written = child
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(text.as_bytes());
    let status = child.wait()?;
    written?;
    if !status.success() {
        return Err(std::io::Error::other(status.to_string()));
    }
    Ok(())
}

/// Also hands a selection to the local clipboard without blocking its caller.
pub fn copy_local(text: &str) {
    if let Some(command) = native_writer() {
        let text = text.to_owned();
        std::thread::spawn(move || {
            let _ = write_native(command, &text);
        });
    }
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | (*b as u32) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osc52_carries_base64_text() {
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(osc52("hi", false), b"\x1b]52;c;aGk=\x07".to_vec());
        assert_eq!(
            osc52("hi", true),
            b"\x1bPtmux;\x1b\x1b]52;c;aGk=\x07\x1b\\".to_vec()
        );
    }
}
