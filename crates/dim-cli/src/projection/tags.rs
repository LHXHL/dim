//! Grouping a leading `<thinking>`…`</thinking>` section for display. The
//! tag is the model's own text and every byte of it reaches the Timeline;
//! this scan only decides what the transcript row carries as its answer and
//! what moves into the thought row beside it. A `<thinking>` that follows
//! text, one the reply never closes, and one whose open tag the text breaks
//! all stay the literal text they are.
//!
//! Whitespace ahead of the tag is inside it when the tag is certain. While
//! the scan is undecided — the bytes so far are whitespace and a partial
//! open tag — nothing is exposed: a streaming row holds the undecided bytes
//! back, and a scan that never resolves settles as the literal text it is.
//! The tail of an open section that may still complete the close tag hides
//! the same way until the row ends.
//!
//! The scanner consumes the text once as it streams in: every byte feeds
//! the close tag's matcher exactly once, so a delta scans its own bytes and
//! never re-reads what an earlier delta already matched.

const OPEN: &str = "<thinking>";
const CLOSE: &str = "</thinking>";

#[cfg(test)]
thread_local! {
    static SCAN_BYTES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The bytes the scanner consumed since the last [`take_scanned_bytes`]:
/// the work a delta's scan performs, for the scan bound tests.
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

/// How far the scan resolved. `Literal` and `Grouped` never change when
/// more bytes arrive: a literal start stays literal, and bytes past the
/// close tag are answer again. `Undecided` and `Open` wait on more bytes,
/// and `Flushed` is their end-of-row form: the row shows the literal bytes
/// it is, but a merge with an earlier page still scans the joined text
/// again, since the missing piece of a tag may sit in it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ScanState {
    Undecided,
    Open,
    Literal,
    Grouped,
    Flushed,
}

/// The scan's positions inside the raw bytes. `answer` is what the text row
/// carries and `thought` the tag's content; both are ranges, so feeding the
/// scan's decision to the rows copies only the bytes that are new.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Split {
    pub answer: (usize, usize),
    pub thought: (usize, usize),
    pub state: ScanState,
}

/// The display split of everything scanned so far: `answer` stays on the
/// text row, `thought` is the tag's content, and `state` is how far the
/// scan resolved. The whole-text scan is the incremental scanner's
/// reference, and only the tests read it.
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

/// Split `raw` into its answer and its thought. `complete` marks the end of
/// the row: a scan still undecided or a close tag still open then yields
/// everything it held back as literal answer text.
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
    /// The scan of a row that ended before its open tag resolved: literal
    /// when the bytes already break the tag, flushed when they may still be
    /// one.
    fn flushed_or_literal(raw: &str, rest: &str) -> Scan {
        if !OPEN.starts_with(rest) || rest.len() >= OPEN.len() {
            Scan::literal(raw)
        } else {
            Scan::flushed(raw)
        }
    }
}

/// The tag is open; everything before the first complete close tag is
/// thought, everything after it is answer again. A tail that may still
/// complete the close tag hides until the scan completes; then the whole
/// text is the literal answer it is.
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

/// How many bytes at the end of `content` may still complete the close tag:
/// the longest suffix that is a strict prefix of it.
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
    /// The split of the raw bytes the scanner consumed. `raw` is exactly
    /// those bytes, in order; `complete` marks the end of the row.
    pub(crate) fn scan(&self, raw: &str, complete: bool) -> Scan {
        let split = self.split(complete);
        Scan {
            answer: raw[split.answer.0..split.answer.1].to_string(),
            thought: raw[split.thought.0..split.thought.1].to_string(),
            state: split.state,
        }
    }
}

/// The incremental scan of one assistant text block. `Lead` skips the
/// whitespace ahead of a possible open tag, `OpenTag` matches the tag one
/// byte at a time, `Open` matches the close tag against the content, and a
/// terminal phase means the decision no more bytes can change. Positions
/// index the bytes in the order they arrived: the scanner never stores the
/// text itself, and never looks back at a byte it already consumed.
pub(crate) struct Scanner {
    phase: Phase,
    /// The bytes consumed so far: the end position of the raw text.
    seen: usize,
    /// The content's start: the byte right after the open tag.
    content_start: usize,
    /// The end of the first close tag, once it completed.
    close_end: usize,
    /// How much of the close tag the content's tail currently is: at most
    /// one byte grows per byte consumed, so the thought the scan discloses
    /// only ever grows.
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
    /// Feed the next bytes of the block. Every byte enters exactly once,
    /// wherever the scan stands: a settled scan just counts them.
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
                    // The close tag's only `<` is its first byte, so a
                    // mismatch restarts the match and the byte that broke it
                    // is content. The held tail is `matched` itself: the part
                    // of the close tag the stream may still complete.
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

    /// The bytes are the literal text from here on: the projection drops a
    /// start it could never see the beginning of, and no later byte changes
    /// that decision.
    pub(crate) fn flush(&mut self) {
        self.phase = Phase::Literal;
    }

    /// The split of everything consumed so far. `complete` marks the end of
    /// the row: an unresolved scan yields the bytes it held back as literal
    /// answer text.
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

    /// However the bytes arrive, the incremental scanner lands on the scan
    /// the whole text makes: every two-way split of each reply, plus a few
    /// three-way splits, matches the batch scan byte for byte. The replies
    /// are plain ASCII, so every byte boundary is a valid split point.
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
