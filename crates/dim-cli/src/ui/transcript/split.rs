//! How much of a streaming Markdown buffer is closed.
//!
//! A block's rendering depends on all of it (a table's column widths, a list's
//! numbering, a fence's highlighting), so only text before the start of the
//! last block can be committed. This is the contract of the current
//! `splitStreamingMarkdown`, byte offsets instead of UTF-16 units.

/// Result of [`split_streaming_markdown`].
#[derive(Debug, PartialEq, Eq)]
pub struct StreamingSplit {
    /// Byte length of the prefix made of closed blocks.
    pub settled_len: usize,
    /// Info string of a fence that is still open at the end of the buffer.
    pub open_fence_info: Option<String>,
    /// That fence's marker run (```` ``` ````, `~~~~`): it closes the fence.
    pub open_fence: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Context {
    None,
    List,
    Quote,
    Table,
}

fn is_list_item(line: &str) -> bool {
    let body = line.trim_start_matches(' ');
    if line.len() - body.len() > 3 {
        return false;
    }
    let mut chars = body.chars();
    match chars.next() {
        Some('-' | '+' | '*') => chars.next().is_some_and(char::is_whitespace),
        Some(c) if c.is_ascii_digit() => {
            let digits = body.chars().take_while(char::is_ascii_digit).count();
            digits <= 9
                && matches!(body[digits..].chars().next(), Some('.' | ')'))
                && body[digits + 1..]
                    .chars()
                    .next()
                    .is_some_and(char::is_whitespace)
        }
        _ => false,
    }
}

/// Two or more leading whitespace characters followed by non-whitespace.
fn is_indented(line: &str) -> bool {
    let lead = line.chars().take_while(|c| c.is_whitespace()).count();
    lead >= 2 && line.chars().nth(lead).is_some_and(|c| !c.is_whitespace())
}

fn continues_block(line: &str, context: Context) -> bool {
    match context {
        Context::List => is_list_item(line) || is_indented(line),
        Context::Quote => line.starts_with('>'),
        Context::Table => line.contains('|'),
        Context::None => false,
    }
}

fn block_context(line: &str, current: Context) -> Context {
    if is_list_item(line) {
        return Context::List;
    }
    if line.starts_with('>') {
        return Context::Quote;
    }
    if current == Context::List && is_indented(line) {
        return Context::List;
    }
    if line.contains('|') {
        Context::Table
    } else {
        Context::None
    }
}

/// An opening fence: up to three spaces, then three or more backticks or
/// tildes; returns (fence run, info string). A backtick fence's info string
/// carries no backtick, the same rule `FenceOpen::parse` applies before
/// pulldown-cmark accepts the opener.
fn opening_fence(line: &str) -> Option<(&str, &str)> {
    let body = line.trim_start_matches(' ');
    if line.len() - body.len() > 3 {
        return None;
    }
    let marker = body.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let run = body.chars().take_while(|c| *c == marker).count();
    if run < 3 {
        return None;
    }
    let info = body[run..].trim();
    if marker == '`' && info.contains('`') {
        return None;
    }
    Some((&body[..run], info))
}

pub(crate) fn closes_fence(line: &str, fence: &str) -> bool {
    if line.chars().take_while(|c| c.is_whitespace()).count() > 3 {
        return false;
    }
    let body = line.trim();
    let marker = fence.chars().next().unwrap_or('`');
    body.len() >= fence.len() && body.chars().all(|c| c == marker)
}

/// A fence the renderer draws from its whole source (a mermaid diagram)
/// rather than line by line.
pub(crate) fn is_diagram(info: Option<&str>) -> bool {
    info.and_then(|info| info.split_whitespace().next())
        .is_some_and(|lang| lang.eq_ignore_ascii_case("mermaid"))
}

#[derive(Clone)]
struct ScanState {
    fence: Option<String>,
    fence_info: Option<String>,
    last_start: usize,
    previous_blank: bool,
    context: Context,
}

impl ScanState {
    fn new() -> Self {
        ScanState {
            fence: None,
            fence_info: None,
            last_start: 0,
            previous_blank: true,
            context: Context::None,
        }
    }

    /// The one-line transition of [`split_streaming_markdown`], over a line
    /// without its newline, starting at `line_start`.
    fn line(&mut self, line: &str, line_start: usize) {
        if let Some(open) = &self.fence {
            if closes_fence(line, open) {
                self.fence = None;
                self.fence_info = None;
                self.previous_blank = false;
                self.context = Context::None;
            }
            return;
        }
        if let Some((run, info)) = opening_fence(line) {
            self.last_start = line_start;
            self.fence = Some(run.to_owned());
            self.fence_info = Some(info.to_owned());
            self.previous_blank = false;
            self.context = Context::None;
            return;
        }
        if line.trim().is_empty() {
            self.previous_blank = true;
            return;
        }
        if self.previous_blank && !continues_block(line, self.context) {
            self.last_start = line_start;
        }
        self.previous_blank = false;
        self.context = block_context(line, self.context);
    }

    fn split(&self, end: usize) -> StreamingSplit {
        StreamingSplit {
            settled_len: self.last_start.min(end),
            open_fence_info: self.fence_info.clone(),
            open_fence: self.fence.clone(),
        }
    }
}

pub fn split_streaming_markdown(text: &str) -> StreamingSplit {
    let mut state = ScanState::new();
    let mut offset = 0usize;
    for line in text.split('\n') {
        let line_start = offset;
        offset += line.len() + 1;
        state.line(line, line_start);
    }
    state.split(text.len())
}

/// The open fence both texts still sit inside across the shared prefix: the
/// restart may resume at the end of the last finished body line they share.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OpenFenceResume {
    /// Start of the fence's opener line: also the last closed block boundary.
    pub window_start: usize,
    /// End of the last body line finished within the shared prefix.
    pub body_end: usize,
    /// End of the opener line without its newline: the factory's input slice.
    pub opener_end: usize,
    /// The fence's marker run, for the scanner rewound into the fence.
    pub marker: String,
}

/// Where a rewrite may resume layout: `resume_at` is the furthest offset the
/// rows already written stand for in both texts — the last block boundary
/// closed on both sides, or the last shared finished body line of a fence
/// still open in both. `block_end` is that boundary itself, for callers the
/// fence resume cannot serve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SharedPrefix {
    pub resume_at: usize,
    pub block_end: usize,
    pub fence: Option<OpenFenceResume>,
}

/// The last block boundary closed in both `committed` and `revised` inside
/// their shared prefix. Only a boundary both texts close may cut the rows
/// already written: a position one side reads as mid-block — a paragraph
/// folding onto the next line, a loose table or list continuing across blank
/// lines — would slice new rows out of lines scrollback already printed.
pub(crate) fn shared_prefix_split(committed: &str, revised: &str) -> SharedPrefix {
    // The longest common byte prefix, backed off to a UTF-8 boundary.
    let bytes = committed.len().min(revised.len());
    let mut common = 0usize;
    while common < bytes && committed.as_bytes()[common] == revised.as_bytes()[common] {
        common += 1;
    }
    while !committed.is_char_boundary(common) {
        common -= 1;
    }
    let zero = SharedPrefix {
        resume_at: 0,
        block_end: 0,
        fence: None,
    };
    if common == 0 {
        return zero;
    }

    // Lines finished before `common` are byte-identical in both texts, so
    // one scan over them is both texts' scan: its state and the boundary
    // history it records are shared. The positions where `last_start` moves
    // are exactly the starts of blocks everything before them closed.
    let mut shared = ScanState::new();
    let mut boundaries = vec![0usize];
    let mut pos = 0usize;
    while pos < common {
        let rest = &committed[pos..];
        let Some(at) = rest.find('\n') else { break };
        if pos + at + 1 > common {
            break;
        }
        let line = &rest[..at];
        let start = pos;
        pos += at + 1;
        let before = shared.last_start;
        shared.line(line, start);
        if shared.last_start != before && shared.last_start <= common {
            boundaries.push(shared.last_start);
        }
    }

    // The first line of either text not finished inside the shared prefix
    // starts or straddles `common`; whether it opens a new block is that
    // side's own affair. A side whose text ends exactly at `common` closes
    // its tail with the stream, and a side diverging in blank lines only
    // loses nothing to a cut the blanks already closed — both count `common`
    // as a boundary of their own only when the tail before it is fully
    // closed: outside a fence, after a blank line, clear of a loose block.
    fn divergent_line_at(text: &str, common: usize) -> Option<(usize, &str)> {
        let mut ls = 0usize;
        for line in text.split('\n') {
            if ls >= common {
                return Some((ls, line));
            }
            if ls + line.len() + 1 > common {
                return (ls + line.len() >= common).then_some((ls, line));
            }
            ls += line.len() + 1;
        }
        None
    }
    let side_boundaries = |text: &str| -> Vec<usize> {
        let mut found = Vec::new();
        match divergent_line_at(text, common) {
            Some((ls, line)) => {
                let mut state = shared.clone();
                state.line(line, ls);
                if state.last_start == ls {
                    found.push(ls);
                }
                if line.trim().is_empty()
                    && shared.fence.is_none()
                    && shared.previous_blank
                    && shared.context == Context::None
                {
                    found.push(common);
                }
            }
            None => {
                if shared.fence.is_none()
                    && shared.previous_blank
                    && shared.context == Context::None
                {
                    found.push(common);
                }
            }
        }
        found
    };
    let committed_side = side_boundaries(committed);
    let revised_side = side_boundaries(revised);

    let mut block_end = 0usize;
    for candidate in boundaries
        .iter()
        .chain(committed_side.iter())
        .copied()
        .filter(|at| *at <= common)
    {
        if (candidate == 0
            || boundaries.contains(&candidate)
            || committed_side.contains(&candidate))
            && (candidate == 0
                || boundaries.contains(&candidate)
                || revised_side.contains(&candidate))
            && candidate > block_end
        {
            block_end = candidate;
        }
    }

    // Inside a fence both texts still share, finished body lines commit one
    // at a time: the last finished line they share ends a resumable position
    // even when no block boundary survives the divergence. Diagrams render
    // only from their whole source, so they cannot resume line-wise.
    let mut fence = None;
    if block_end < common
        && let Some(marker) = &shared.fence
        && !is_diagram(shared.fence_info.as_deref())
    {
        let window_start = shared.last_start;
        if window_start == block_end
            && let Some(opener_nl) = committed[window_start..common].find('\n')
        {
            let opener_end = window_start + opener_nl;
            let body_start = opener_end + 1;
            if body_start < common
                && let Some(at) = committed[body_start..common].rfind('\n')
            {
                let body_end = body_start + at + 1;
                if body_end > body_start {
                    fence = Some(OpenFenceResume {
                        window_start,
                        body_end,
                        opener_end,
                        marker: marker.clone(),
                    });
                }
            }
        }
    }
    let resume_at = fence.as_ref().map_or(block_end, |fence| fence.body_end);
    if resume_at == 0 {
        return zero;
    }
    SharedPrefix {
        resume_at,
        block_end,
        fence,
    }
}

/// A streaming Markdown scanner that consumes one buffer line by line as the
/// lines complete, keeping the fence context and the settlement watermark
/// across appends.
///
/// Scanning a buffer through incremental `advance` calls is byte-for-byte
/// the scan of the whole buffer: every transition is a pure function of one
/// line and the state behind it, so folding the lines in pieces is folding
/// them once. The trailing fragment — what `str::split('\n')` yields last,
/// including the empty fragment after a trailing newline — is applied to a
/// shadow of the state each time, exactly as a whole scan applies it without
/// persisting it. Positions are absolute in the stream's own text, so the
/// input may be a trimmed suffix of it.
pub struct Scanner {
    state: ScanState,
    /// Absolute end of the completed lines already folded into `state`:
    /// scanning resumes here, never re-reading them.
    position: usize,
}

#[cfg(test)]
thread_local! {
    /// Bytes of complete lines folded into scanner states in the current
    /// thread: the per-frame work tests count them. The shadow scan of the
    /// trailing fragment does not count — it is the unfinished line itself,
    /// never committed text.
    static SCAN_FOLDED_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub fn take_scanned_bytes() -> usize {
    SCAN_FOLDED_BYTES.with(|cell| cell.replace(0))
}

impl Default for Scanner {
    fn default() -> Self {
        Self::new()
    }
}

impl Scanner {
    pub fn new() -> Self {
        Scanner {
            state: ScanState::new(),
            position: 0,
        }
    }

    /// A scanner whose position rewound to `position`: the lines before it
    /// are folded away as if they were block-final, and scanning resumes
    /// from there. `fence` is the marker run of the fence the position sits
    /// inside, if any; without it the caller can only say the point is clear
    /// of a fence, so the scanner starts the next block at the first
    /// non-blank line. A position mid-line or inside a fence `fence` does
    /// not name is an approximation the caller accepts when it rewinds into
    /// text it cannot re-read.
    pub(crate) fn rewound(position: usize, fence: Option<String>) -> Self {
        Scanner {
            state: ScanState {
                fence,
                fence_info: None,
                last_start: position,
                previous_blank: true,
                context: Context::None,
            },
            position,
        }
    }

    /// Absolute position scanning resumes at: the end of the last complete
    /// line folded in.
    pub fn position(&self) -> usize {
        self.position
    }

    /// Folds every complete line of `input` (whose first byte sits at
    /// absolute `base` in the stream's text) not yet scanned, and returns the
    /// split of the whole text as it stands. `input` must still cover the
    /// scan position: lines are folded exactly once, in order.
    pub fn advance(&mut self, input: &str, base: usize) -> StreamingSplit {
        let end = base + input.len();
        debug_assert!(
            base <= self.position && self.position <= end,
            "the scanner's position must stay covered by the input"
        );
        while self.position < end {
            let rest = &input[self.position - base..];
            let Some(at) = rest.find('\n') else { break };
            let line = &rest[..at];
            #[cfg(test)]
            SCAN_FOLDED_BYTES.with(|cell| cell.set(cell.get() + line.len() + 1));
            let line_start = self.position;
            self.state.line(line, line_start);
            self.position += at + 1;
        }
        // The fragment after the last newline is a line in `str::split('\n')`
        // terms — possibly empty — and a whole scan applies it once. It is
        // applied to a shadow so the next append scans it again as part of
        // the line it completes.
        let mut shadow = self.state.clone();
        let fragment = &input[self.position - base..];
        shadow.line(fragment, self.position);
        shadow.split(end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settled(text: &str) -> &str {
        &text[..split_streaming_markdown(text).settled_len]
    }

    #[test]
    fn a_single_unfinished_paragraph_is_never_settled() {
        assert_eq!(settled("Hello wor"), "");
        assert_eq!(settled("Hello world.\n"), "");
    }

    #[test]
    fn a_blank_line_then_new_text_settles_the_previous_block() {
        assert_eq!(settled("First.\n\nSecond"), "First.\n\n");
        assert_eq!(
            settled("First.\n\nSecond.\n\nThird"),
            "First.\n\nSecond.\n\n"
        );
    }

    #[test]
    fn an_open_fence_holds_everything_from_its_opening_line() {
        let text = "Intro.\n\n```rust\nfn main() {\n\n    println!();\n";
        let split = split_streaming_markdown(text);
        assert_eq!(&text[..split.settled_len], "Intro.\n\n");
        assert_eq!(split.open_fence_info.as_deref(), Some("rust"));
    }

    #[test]
    fn a_closed_fence_settles_once_the_next_block_starts() {
        let text = "```sh\nls\n```\n\nNext";
        let split = split_streaming_markdown(text);
        assert_eq!(&text[..split.settled_len], "```sh\nls\n```\n\n");
        assert_eq!(split.open_fence_info, None);
    }

    #[test]
    fn loose_lists_quotes_and_tables_stay_one_block() {
        let list = "1. one\n\n2. two\n\n3. thr";
        assert_eq!(settled(list), "");
        let quote = "> a\n\n> b\n\nplain";
        assert_eq!(settled(quote), "> a\n\n> b\n\n");
        let table = "| a | b |\n|---|---|\n| 1 | 2 |\n\n| 3 | 4 |";
        assert_eq!(settled(table), "");
        let nested = "- item\n\n  continued\n\nNext paragraph";
        assert_eq!(settled(nested), "- item\n\n  continued\n\n");
    }

    #[test]
    fn tilde_fences_and_longer_closers() {
        let text = "~~~\ncode\n~~~~\n\nafter";
        assert_eq!(settled(text), "~~~\ncode\n~~~~\n\n");
        let open = "````\ncode\n```\nstill code";
        assert_eq!(settled(open), "");
        assert_eq!(
            split_streaming_markdown(open).open_fence_info.as_deref(),
            Some("")
        );
    }

    /// A line pulldown-cmark reads as plain text is no opener here either:
    /// a backtick fence's info string carries no backtick, and indentation
    /// is at most three spaces — a tab is four columns.
    #[test]
    fn fence_openers_reject_backtick_info_and_tab_indentation() {
        for text in ["```rust`x\nbody\n", "\t```rust\nbody\n"] {
            let split = split_streaming_markdown(text);
            assert_eq!(split.open_fence, None, "{text:?}");
            assert_eq!(split.settled_len, 0, "{text:?}");
        }
        assert_eq!(
            split_streaming_markdown("~~~`x\ncode\n")
                .open_fence
                .as_deref(),
            Some("~~~"),
            "a tilde fence's info string may carry backticks"
        );
    }

    #[test]
    fn offsets_are_byte_offsets_on_char_boundaries() {
        let text = "中文段落。\n\n第二段";
        assert!(text.is_char_boundary(split_streaming_markdown(text).settled_len));
        assert_eq!(settled(text), "中文段落。\n\n");
    }

    /// An incrementally scanned buffer splits exactly as the whole scan of
    /// the same buffer, at every append step, however the input is chunked —
    /// including a chunk boundary inside a fence, inside the closing marker
    /// and after a trailing newline.
    #[test]
    fn incremental_scanning_matches_the_whole_scan_at_every_step() {
        let texts = [
            "First.\n\nSecond.\n\nThird",
            "Intro.\n\n```rust\nfn main() {\n\n    println!();\n",
            "```sh\nls\n```\n\nNext",
            "1. one\n\n2. two\n\n3. thr",
            "~~~\ncode\n~~~~\n\nafter",
            "````\ncode\n```\nstill code",
            "中文段落。\n\n第二段",
            "```rust\nfn a() {}\n",
            "text ending in a newline\n",
            "text ending in a blank line\n\n",
            "```\nopen fence at end\n",
        ];
        for text in texts {
            for chunk in [1usize, 2, 3, 7, text.len().max(1)] {
                let mut scanner = Scanner::new();
                let mut fed = 0;
                while fed < text.len() {
                    let end = (fed + chunk).min(text.len());
                    let mut end = end;
                    while !text.is_char_boundary(end) {
                        end += 1;
                    }
                    let split = scanner.advance(&text[..end], 0);
                    let whole = split_streaming_markdown(&text[..end]);
                    assert_eq!(
                        split, whole,
                        "chunk {chunk} of {text:?} at {end}: incremental {split:?} != whole {whole:?}"
                    );
                    fed = end;
                }
            }
        }
    }

    /// Scanning a trimmed suffix — the input rolling forward as the buffer is
    /// trimmed behind the scan position — gives the same splits as scanning
    /// the whole text: positions are absolute and nothing scanned is re-read.
    #[test]
    fn a_trimmed_input_scans_like_the_whole_text() {
        let text = "Intro.\n\n```rust\nfn a() {}\nfn b() {}\nfn c";
        let mut scanner = Scanner::new();
        let mut base = 0usize;
        let mut buffer = String::new();
        let mut fed = 0usize;
        for end in [8, 20, 30, 38, text.len()] {
            buffer.push_str(&text[fed..end]);
            fed = end;
            let split = scanner.advance(&buffer, base);
            let whole = split_streaming_markdown(&text[..end]);
            assert_eq!(split, whole, "at {end}: {split:?} != {whole:?}");
            // Trim the buffer the way the planner's watermark allows: never
            // past the scan position.
            let floor = split.settled_len.min(scanner.position());
            if floor > base {
                buffer.drain(..floor - base);
                base = floor;
            }
        }
    }

    /// The scan position never moves backwards and never re-reads a completed
    /// line: appending one line to a long scanned prefix folds only that line.
    #[test]
    fn scanning_costs_the_new_lines_only() {
        let mut scanner = Scanner::new();
        let mut text = String::new();
        for n in 0..40 {
            text.push_str(&format!("fn line_{n}() {{}}\n"));
        }
        scanner.advance(&text, 0);
        let folded = take_scanned_bytes();
        assert_eq!(folded, text.len(), "the first scan folds the whole input");
        take_scanned_bytes();
        let before = text.len();
        text.push_str("fn one_more() {}\n");
        scanner.advance(&text, 0);
        assert_eq!(
            take_scanned_bytes(),
            text.len() - before,
            "only the appended line is folded"
        );
        scanner.advance(&text, 0);
        assert_eq!(take_scanned_bytes(), 0, "an unchanged frame folds nothing");
    }
}
