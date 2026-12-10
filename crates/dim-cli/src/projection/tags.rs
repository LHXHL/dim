const OPEN: &str = "<thinking>";
const CLOSE: &str = "</thinking>";

#[cfg(test)]
thread_local! {
    static SCAN_BYTES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn take_scanned_bytes() -> u64 {
    SCAN_BYTES.with(|cell| cell.replace(0))
}

#[cfg(test)]
fn count(bytes: usize) {
    SCAN_BYTES.with(|cell| cell.set(cell.get() + bytes as u64));
}

#[cfg(not(test))]
fn count(_bytes: usize) {}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ScanState {
    Undecided,
    Open,
    Literal,
    Grouped,
    Flushed,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Split {
    pub answer: (usize, usize),
    pub thought: (usize, usize),
    pub state: ScanState,
}

#[cfg(test)]
#[derive(Clone)]
pub(crate) struct Scan {
    pub answer: String,
    pub thought: String,
    pub state: ScanState,
}

#[cfg(test)]
impl Scan {
    fn flushed(raw: &str) -> Scan {
        Scan {
            answer: raw.to_string(),
            thought: String::new(),
            state: ScanState::Flushed,
        }
    }

    fn literal(raw: &str) -> Scan {
        Scan {
            answer: raw.to_string(),
            thought: String::new(),
            state: ScanState::Literal,
        }
    }
}

#[cfg(test)]
pub(crate) fn scan(raw: &str, complete: bool) -> Scan {
    let lead = raw.len()
        - raw
            .trim_start_matches(|c: char| c.is_ascii_whitespace())
            .len();
    let rest = &raw[lead..];
    if rest.starts_with(OPEN) {
        return scan_close(raw, lead + OPEN.len(), complete);
    }
    if complete {
        return Scan::flushed_or_literal(raw, rest);
    }
    if !OPEN.starts_with(rest) || rest.len() >= OPEN.len() {
        return Scan::literal(raw);
    }
    Scan {
        answer: String::new(),
        thought: String::new(),
        state: ScanState::Undecided,
    }
}

#[cfg(test)]
impl Scan {
    fn flushed_or_literal(raw: &str, rest: &str) -> Scan {
        if !OPEN.starts_with(rest) || rest.len() >= OPEN.len() {
            Scan::literal(raw)
        } else {
            Scan::flushed(raw)
        }
    }
}

#[cfg(test)]
fn scan_close(raw: &str, start: usize, complete: bool) -> Scan {
    if let Some(at) = raw[start..].find(CLOSE) {
        let close = start + at;
        return Scan {
            answer: raw[close + CLOSE.len()..].to_string(),
            thought: raw[start..close].to_string(),
            state: ScanState::Grouped,
        };
    }
    if complete {
        return Scan::flushed(raw);
    }
    let content = &raw[start..];
    let held = held_close_prefix(content);
    Scan {
        answer: String::new(),
        thought: content[..content.len() - held].to_string(),
        state: ScanState::Open,
    }
}

#[cfg(test)]
fn held_close_prefix(content: &str) -> usize {
    let bytes = content.as_bytes();
    let close = CLOSE.as_bytes();
    let mut len = bytes.len().min(close.len() - 1);
    while len > 0 {
        if close[..len] == bytes[bytes.len() - len..] {
            return len;
        }
        len -= 1;
    }
    0
}

#[cfg(test)]
impl Scanner {
    pub(crate) fn scan(&self, raw: &str, complete: bool) -> Scan {
        let split = self.split(complete);
        Scan {
            answer: raw[split.answer.0..split.answer.1].to_string(),
            thought: raw[split.thought.0..split.thought.1].to_string(),
            state: split.state,
        }
    }
}

pub(crate) struct Scanner {
    phase: Phase,
    seen: usize,
    content_start: usize,
    close_end: usize,
    matched: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    Lead,
    OpenTag,
    Open,
    Literal,
    Grouped,
}

impl Default for Scanner {
    fn default() -> Self {
        Scanner {
            phase: Phase::Lead,
            seen: 0,
            content_start: 0,
            close_end: 0,
            matched: 0,
        }
    }
}

impl Scanner {
    pub(crate) fn advance(&mut self, bytes: &[u8]) {
        count(bytes.len());
        for &byte in bytes {
            self.seen += 1;
            match self.phase {
                Phase::Lead => {
                    if ascii_whitespace(byte) {
                        continue;
                    }
                    self.phase = if byte == OPEN.as_bytes()[0] {
                        self.matched = 1;
                        Phase::OpenTag
                    } else {
                        Phase::Literal
                    };
                }
                Phase::OpenTag => {
                    if byte == OPEN.as_bytes()[self.matched] {
                        self.matched += 1;
                        if self.matched == OPEN.len() {
                            self.phase = Phase::Open;
                            self.content_start = self.seen;
                            self.matched = 0;
                        }
                    } else {
                        self.phase = Phase::Literal;
                    }
                }
                Phase::Open => {
                    if byte == CLOSE.as_bytes()[self.matched] {
                        self.matched += 1;
                        if self.matched == CLOSE.len() {
                            self.phase = Phase::Grouped;
                            self.close_end = self.seen;
                            self.matched = 0;
                        }
                    } else {
                        self.matched = usize::from(byte == CLOSE.as_bytes()[0]);
                    }
                }
                Phase::Literal | Phase::Grouped => {}
            }
        }
    }

    pub(crate) fn flush(&mut self) {
        self.phase = Phase::Literal;
    }

    pub(crate) fn split(&self, complete: bool) -> Split {
        let whole = (0, self.seen);
        let nothing = (0, 0);
        match self.phase {
            Phase::Lead | Phase::OpenTag => {
                if complete {
                    Split {
                        answer: whole,
                        thought: nothing,
                        state: ScanState::Flushed,
                    }
                } else {
                    Split {
                        answer: nothing,
                        thought: nothing,
                        state: ScanState::Undecided,
                    }
                }
            }
            Phase::Literal => Split {
                answer: whole,
                thought: nothing,
                state: ScanState::Literal,
            },
            Phase::Open => {
                if complete {
                    return Split {
                        answer: whole,
                        thought: nothing,
                        state: ScanState::Flushed,
                    };
                }
                let disclosed = self.seen - self.matched;
                Split {
                    answer: nothing,
                    thought: (self.content_start, disclosed),
                    state: ScanState::Open,
                }
            }
            Phase::Grouped => Split {
                answer: (self.close_end, self.seen),
                thought: (self.content_start, self.close_end - CLOSE.len()),
                state: ScanState::Grouped,
            },
        }
    }
}

fn ascii_whitespace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | 0x0C | b'\r')
}

#[cfg(test)]
mod tests {
    use super::{ScanState, Scanner, scan};

    #[test]
    fn the_incremental_scan_matches_the_batch_scan_at_every_delta_boundary() {
        let replies = [
            "<thinking>\nINNER\n</thinking>\n\nFINAL",
            "<thinking>\nNEVER-CLOSED",
            "<thin\nSTILL-TEXT",
            "inline <thinking>not a tag</thinking> ANSWER",
            "\n  <thinking>w</thinking>a",
            "<thinking>x</</thinking>done",
            "<thinking>abc</th",
            "<thinking></thinking>answer",
            "plain text",
        ];
        for reply in replies {
            for complete in [false, true] {
                let expected = scan(reply, complete);
                for first in 0..reply.len() {
                    let mut scanner = Scanner::default();
                    scanner.advance(&reply.as_bytes()[..first]);
                    scanner.advance(&reply.as_bytes()[first..]);
                    let incremental = scanner.scan(reply, complete);
                    assert_eq!(
                        (
                            incremental.answer.as_str(),
                            incremental.thought.as_str(),
                            incremental.state
                        ),
                        (
                            expected.answer.as_str(),
                            expected.thought.as_str(),
                            expected.state
                        ),
                        "{reply:?} complete={complete} split at byte {first}"
                    );
                }
                for first in [1, reply.len() / 2] {
                    for second in [reply.len() / 2 + 1, reply.len() - 1] {
                        if first >= second || second >= reply.len() {
                            continue;
                        }
                        let mut scanner = Scanner::default();
                        scanner.advance(&reply.as_bytes()[..first]);
                        scanner.advance(&reply.as_bytes()[first..second]);
                        scanner.advance(&reply.as_bytes()[second..]);
                        let incremental = scanner.scan(reply, complete);
                        assert_eq!(
                            (
                                incremental.answer.as_str(),
                                incremental.thought.as_str(),
                                incremental.state
                            ),
                            (
                                expected.answer.as_str(),
                                expected.thought.as_str(),
                                expected.state
                            ),
                            "{reply:?} complete={complete} split at bytes {first} and {second}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_complete_tag_groups() {
        let scan = scan("<thinking>\nINNER\n</thinking>\n\nFINAL", true);
        assert_eq!(scan.thought, "\nINNER\n");
        assert_eq!(scan.answer, "\n\nFINAL");
        assert_eq!(scan.state, ScanState::Grouped);
    }

    #[test]
    fn text_before_the_tag_stays_verbatim() {
        let scan = scan("inline <thinking>not a tag</thinking> ANSWER", true);
        assert_eq!(scan.answer, "inline <thinking>not a tag</thinking> ANSWER");
        assert_eq!(scan.thought, "");
        assert_eq!(scan.state, ScanState::Literal);
    }

    #[test]
    fn whitespace_before_the_tag_is_inside_it() {
        let scan = scan("\n  <thinking>w</thinking>a", true);
        assert_eq!(scan.thought, "w");
        assert_eq!(scan.answer, "a");
    }

    #[test]
    fn whitespace_followed_by_text_stays_verbatim() {
        let scan = scan("\n  plain", true);
        assert_eq!(scan.answer, "\n  plain");
        assert_eq!(scan.state, ScanState::Literal);
    }

    #[test]
    fn a_broken_open_tag_is_literal() {
        let scan = scan("<thinkinXmore", true);
        assert_eq!(scan.answer, "<thinkinXmore");
        assert_eq!(scan.state, ScanState::Literal);
    }

    #[test]
    fn an_unclosed_tag_settles_as_its_literal_bytes() {
        let scan = scan("<thinking>\nNEVER-CLOSED", true);
        assert_eq!(scan.answer, "<thinking>\nNEVER-CLOSED");
        assert_eq!(scan.thought, "");
        assert_eq!(scan.state, ScanState::Flushed);
    }

    #[test]
    fn a_split_open_token_is_literal() {
        let scan = scan("<thin\nSTILL-TEXT", true);
        assert_eq!(scan.answer, "<thin\nSTILL-TEXT");
        assert_eq!(scan.state, ScanState::Literal);
    }

    #[test]
    fn streaming_hides_the_undecided_tail() {
        let scan = scan("<thinking>abc</th", false);
        assert_eq!(scan.thought, "abc");
        assert_eq!(scan.answer, "");
        assert_eq!(scan.state, ScanState::Open);
    }

    #[test]
    fn an_unfinished_close_tail_flushes_as_text() {
        let scan = scan("<thinking>abc</th", true);
        assert_eq!(scan.thought, "");
        assert_eq!(scan.answer, "<thinking>abc</th");
        assert_eq!(scan.state, ScanState::Flushed);
    }

    #[test]
    fn a_restarted_close_inside_the_tail_still_closes() {
        let scan = scan("<thinking>x</</thinking>done", false);
        assert_eq!(scan.thought, "x</");
        assert_eq!(scan.answer, "done");
        assert_eq!(scan.state, ScanState::Grouped);
    }

    #[test]
    fn whitespace_only_streams_empty() {
        let hidden = scan("\n  ", false);
        assert_eq!(hidden.answer, "");
        assert_eq!(hidden.state, ScanState::Undecided);
        let flushed = scan("\n  ", true);
        assert_eq!(flushed.answer, "\n  ");
    }

    #[test]
    fn an_empty_tag_groups_nothing() {
        let scan = scan("<thinking></thinking>answer", true);
        assert_eq!(scan.thought, "");
        assert_eq!(scan.answer, "answer");
        assert_eq!(scan.state, ScanState::Grouped);
    }

    #[test]
    fn multi_byte_content_copies_through() {
        let scan = scan("<thinking>思考中</thinking>回答", true);
        assert_eq!(scan.thought, "思考中");
        assert_eq!(scan.answer, "回答");
    }
}
