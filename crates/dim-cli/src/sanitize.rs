#[cfg(test)]
thread_local! {
    static SANITIZE_INPUT_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn take_sanitized_bytes() -> usize {
    SANITIZE_INPUT_BYTES.with(|cell| cell.replace(0))
}

pub fn safe(text: &str) -> String {
    #[cfg(test)]
    SANITIZE_INPUT_BYTES.with(|cell| cell.set(cell.get() + text.len()));
    let mut sanitizer = Sanitizer::default();
    text.chars()
        .filter_map(|ch| sanitizer.character(ch))
        .collect()
}

#[derive(Clone, Default)]
pub(crate) struct Sanitizer {
    escape: u8,
}

impl Sanitizer {
    pub(crate) fn extend(&mut self, out: &mut String, text: &str) {
        #[cfg(test)]
        SANITIZE_INPUT_BYTES.with(|cell| cell.set(cell.get() + text.len()));
        for ch in text.chars() {
            if let Some(ch) = self.character(ch) {
                out.push(ch);
            }
        }
    }

    pub(crate) fn character(&mut self, ch: char) -> Option<char> {
        match self.escape {
            1 => {
                self.escape = match ch {
                    '[' => 2,
                    ']' | 'P' | '_' | '^' => 3,
                    _ => 0,
                }
            }
            2 => {
                if ('@'..='~').contains(&ch) {
                    self.escape = 0;
                }
            }
            3 => {
                if ch == '\u{7}' || ch == '\u{9c}' {
                    self.escape = 0;
                } else if ch == '\u{1b}' {
                    self.escape = 4;
                }
            }
            4 => self.escape = if ch == '\\' { 0 } else { 3 },
            _ => match ch {
                '\u{1b}' => self.escape = 1,
                '\u{9b}' => self.escape = 2,
                '\u{9d}' => self.escape = 3,
                '\n' | '\t' => return Some(ch),
                ch if !ch.is_control()
                    && !matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') =>
                {
                    return Some(ch);
                }
                _ => {}
            },
        };
        None
    }
}

pub fn safe_line(text: &str) -> String {
    let mut folded = String::with_capacity(text.len());
    for ch in text.chars() {
        folded.push(match ch {
            '\n' | '\r' | '\t' => ' ',
            ch => ch,
        });
    }
    safe(&folded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_escape_sequence_split_across_appends_is_stripped_once() {
        for split_at in 1..7usize {
            let text = "ab\u{1b}[31mcd";
            let mut sanitizer = Sanitizer::default();
            let mut out = String::new();
            sanitizer.extend(&mut out, &text[..split_at]);
            sanitizer.extend(&mut out, &text[split_at..]);
            assert_eq!(out, safe(text), "split at {split_at}");
            assert_eq!(out, "abcd");
        }
    }
}
