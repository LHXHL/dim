#[derive(Debug, PartialEq, Eq)]
pub struct StreamingSplit {
    pub settled_len: usize,
    pub open_fence_info: Option<String>,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OpenFenceResume {
    pub window_start: usize,
    pub body_end: usize,
    pub opener_end: usize,
    pub marker: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SharedPrefix {
    pub resume_at: usize,
    pub block_end: usize,
    pub fence: Option<OpenFenceResume>,
}

pub(crate) fn shared_prefix_split(committed: &str, revised: &str) -> SharedPrefix {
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

pub struct Scanner {
    state: ScanState,
    position: usize,
}

#[cfg(test)]
thread_local! {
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

    pub fn position(&self) -> usize {
        self.position
    }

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
            let floor = split.settled_len.min(scanner.position());
            if floor > base {
                buffer.drain(..floor - base);
                base = floor;
            }
        }
    }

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
