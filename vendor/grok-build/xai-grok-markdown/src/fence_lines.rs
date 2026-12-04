//! Incremental syntax highlighting of one fenced code block's body, one
//! source line at a time.
//!
//! The batch renderer highlights a fence body in one syntect pass over the
//! whole block, so a streaming consumer that only ever receives one new
//! finished line at a time would re-parse the entire prefix on every frame.
//! [`FenceLines`] carries syntect's resumable per-line state
//! ([`ParseState`]/[`HighlightState`]) across calls instead: a finished line is
//! highlighted exactly once, and the trailing partial line is highlighted on
//! cloned state so the committed position stays anchored at the last newline.
//!
//! The ratatui `Line` assembly is the one the batch renderer's code-block
//! replacement performs (`render.rs`): the same per-segment style conversion,
//! the same newline splitting, the same line flush. `tests` below pin that a
//! body fed line by line composes into exactly the lines a one-shot batch
//! render of the closed fence produces.

use ratatui::text::{Line, Span};
use syntect::highlighting::{HighlightIterator, HighlightState, Highlighter};
use syntect::parsing::{ParseState, ScopeStack};

use crate::colors::adapt_style;
use crate::parse::style_into_ratatui;
use crate::syntax::Syntect;

type HlLine = Vec<(syntect::highlighting::Style, String)>;

/// Incremental highlighter for one fenced code block body.
///
/// Highlight state lives here, not the source: callers feed each finished
/// line once, and only the trailing partial line is re-highlighted (on cloned
/// state) when it grows. State is bounded: two syntect cursors plus the
/// buffered finished lines not yet taken.
pub struct FenceLines {
    /// syntect parse state after the last newline-terminated line fed.
    parse_state: ParseState,
    /// syntect highlight state after the last newline-terminated line fed.
    highlight_state: HighlightState,
    /// The states as they stood before the youngest line fed: the point a
    /// [`rewind`](Self::rewind) returns to. Width-independent, so a consumer
    /// rebuilding its layout never needs the source of the lines whose rows
    /// already committed; it re-feeds only what the watermark does not
    /// cover, in exactly the state their predecessors left.
    checkpoint: Option<(ParseState, HighlightState)>,
    /// Highlight spans of finished lines not yet taken, oldest first.
    /// Each entry carries the segments of one source line.
    highlighted: std::collections::VecDeque<HlLine>,
    /// True when the fence info names no known syntax: lines pass through
    /// unstyled, the way the batch renderer's untagged-code fallback draws
    /// them (the batch styles them `code_untagged`; callers that strip the
    /// default text colour from code rows see the same result).
    plain: bool,
}

fn highlight_line(
    parse_state: &mut ParseState,
    highlight_state: &mut HighlightState,
    syntect: &Syntect,
    line: &str,
) -> Option<HlLine> {
    let ops = parse_state.parse_line(line, &syntect.syntax_set).ok()?;
    let highlighter = Highlighter::new(&syntect.theme);
    Some(
        HighlightIterator::new(highlight_state, &ops, line, &highlighter)
            .map(|(style, text)| (style, text.to_string()))
            .collect(),
    )
}

impl FenceLines {
    /// A highlighter for the fence's *info* string (`rust`, `python`, or a
    /// line-range citation), resolved with the same rules as the batch
    /// renderer. An unknown syntax falls back to unstyled lines, matching the
    /// batch renderer's untagged-code path.
    pub fn new(syntect: &Syntect, fence_info: &str) -> Self {
        let highlighter = Highlighter::new(&syntect.theme);
        match syntect.find_syntax_for_fence_info(fence_info) {
            Some(syntax) => Self {
                parse_state: ParseState::new(syntax),
                highlight_state: HighlightState::new(&highlighter, ScopeStack::new()),
                checkpoint: None,
                highlighted: std::collections::VecDeque::new(),
                plain: false,
            },
            None => Self {
                parse_state: ParseState::new(syntect.syntax_set.find_syntax_plain_text()),
                highlight_state: HighlightState::new(&highlighter, ScopeStack::new()),
                checkpoint: None,
                highlighted: std::collections::VecDeque::new(),
                plain: true,
            },
        }
    }

    /// [`partial_line`](Self::partial_line) with the unstyled-span treatment
    /// of [`assemble_with`](Self::assemble_with).
    pub fn partial_line_unstyled(
        &self,
        syntect: &Syntect,
        code_background: anstyle::Style,
        unstyled: anstyle::Style,
        partial: &str,
    ) -> Option<Line<'static>> {
        if partial.is_empty() {
            return None;
        }
        let segments = if self.plain {
            Self::unstyled(partial)
        } else {
            let mut parse_state = self.parse_state.clone();
            let mut highlight_state = self.highlight_state.clone();
            highlight_line(&mut parse_state, &mut highlight_state, syntect, partial)?
        };
        Some(Self::assemble_with(
            &segments,
            code_background,
            Some(unstyled),
        ))
    }

    /// Whether the fence info resolved to a known syntax.
    pub fn highlighted(&self) -> bool {
        !self.plain
    }

    /// Whether the lines render without syntax highlighting.
    pub fn plain(&self) -> bool {
        self.plain
    }

    fn unstyled(line: &str) -> HlLine {
        vec![(
            syntect::highlighting::Style::default(),
            line.trim_end_matches('\n').to_string(),
        )]
    }

    /// Feed one finished (newline-terminated) source line, permanently
    /// advancing the highlight state. The line is queued for
    /// [`take_line`](Self::take_line).
    pub fn feed_line(&mut self, syntect: &Syntect, line: &str) {
        debug_assert!(line.ends_with('\n'), "finished lines end with a newline");
        self.checkpoint = Some((self.parse_state.clone(), self.highlight_state.clone()));
        if self.plain {
            self.highlighted.push_back(Self::unstyled(line));
            return;
        }
        // Advance on clones and commit only on success: a parse error leaves
        // syntect's state inconsistent, so the line degrades to unstyled
        // text rather than resuming from a poisoned state.
        let mut parse_state = self.parse_state.clone();
        let mut highlight_state = self.highlight_state.clone();
        match highlight_line(&mut parse_state, &mut highlight_state, syntect, line) {
            Some(segments) => {
                self.parse_state = parse_state;
                self.highlight_state = highlight_state;
                self.highlighted.push_back(segments);
            }
            None => self.highlighted.push_back(Self::unstyled(line)),
        }
    }

    /// Assemble one highlight-line's segments into the ratatui `Line` the
    /// batch renderer emits for it: every segment takes the syntect colour
    /// with the code background underneath, split at embedded newlines, and
    /// the line itself carries the code background style.
    fn assemble(segments: &HlLine, code_background: anstyle::Style) -> Line<'static> {
        Self::assemble_with(segments, code_background, None)
    }

    /// [`assemble`](Self::assemble), with `unstyled` as every span's style:
    /// the untagged-code highlight the batch parse applies to the body of a
    /// fence without a known syntax. Only plain lines reach this.
    fn assemble_with(
        segments: &HlLine,
        code_background: anstyle::Style,
        unstyled: Option<anstyle::Style>,
    ) -> Line<'static> {
        let code_bg: ratatui::style::Style = style_into_ratatui(code_background);
        let mut spans: Vec<Span<'static>> = Vec::new();
        for (syn_style, text) in segments {
            let mut full_style = anstyle_syntect::to_anstyle(*syn_style);
            if let Some(unstyled) = unstyled {
                full_style = unstyled;
            }
            let with_bg = full_style.bg_color(code_background.get_bg_color());
            let adapted = adapt_style(with_bg);
            let ratatui_style = style_into_ratatui(adapted);
            for segment in text.split('\n') {
                if !segment.is_empty() {
                    spans.push(Span::styled(segment.to_string(), ratatui_style));
                }
            }
        }
        Line::from(spans).style(code_bg)
    }

    /// Returns the states to where they stood before the youngest line fed
    /// and drops that line's buffered output, so the line — and anything
    /// after it — can be fed again from scratch. Nothing before the youngest
    /// line changes, so the highlight of a line is always the one its
    /// predecessors fixed, however the caller's layout width moves. Feeding
    /// after a rewind refreshes the checkpoint; rewinding twice without a
    /// feed in between is a no-op.
    pub fn rewind(&mut self) {
        let Some((parse_state, highlight_state)) = self.checkpoint.take() else {
            return;
        };
        self.parse_state = parse_state;
        self.highlight_state = highlight_state;
        self.highlighted.pop_back();
    }

    /// The assembled `Line` of the oldest finished line fed, if any.
    pub fn take_line(&mut self, code_background: anstyle::Style) -> Option<Line<'static>> {
        let segments = self.highlighted.pop_front()?;
        Some(Self::assemble(&segments, code_background))
    }

    /// [`take_line`](Self::take_line) with the unstyled-span treatment of
    /// [`assemble_with`](Self::assemble_with).
    pub fn take_line_unstyled(
        &mut self,
        code_background: anstyle::Style,
        unstyled: anstyle::Style,
    ) -> Option<Line<'static>> {
        let segments = self.highlighted.pop_front()?;
        Some(Self::assemble_with(
            &segments,
            code_background,
            Some(unstyled),
        ))
    }

    /// The assembled `Line` of the trailing partial line (no newline yet),
    /// highlighted on cloned state so the persisted position stays anchored
    /// at the last newline. Returns `None` for empty input.
    pub fn partial_line(
        &self,
        syntect: &Syntect,
        code_background: anstyle::Style,
        partial: &str,
    ) -> Option<Line<'static>> {
        if partial.is_empty() {
            return None;
        }
        let segments = if self.plain {
            Self::unstyled(partial)
        } else {
            let mut parse_state = self.parse_state.clone();
            let mut highlight_state = self.highlight_state.clone();
            highlight_line(&mut parse_state, &mut highlight_state, syntect, partial)?
        };
        Some(Self::assemble(&segments, code_background))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::MarkdownStyle;
    use crate::syntax::test_syntect;
    use crate::{MarkdownBuffers, render_markdown_ratatui_with_buffers_width};

    /// The code-block body lines of a batch render of ` ```{info}\n{body}``` `,
    /// identified through the output's code-block metadata.
    fn batch_body_lines(syntect: &Syntect, info: &str, body: &str) -> Vec<Line<'static>> {
        let source = format!("```{info}\n{body}```");
        let mut buffers = MarkdownBuffers::new();
        let (output, _) = render_markdown_ratatui_with_buffers_width(
            &source,
            MarkdownStyle::default(),
            true,
            &mut buffers,
            Some(syntect),
            None,
        );
        let mut rows: Vec<Line<'static>> = Vec::new();
        for block in &output.code_blocks {
            for index in block.output_line_range.clone() {
                if let Some(line) = output.lines.get(index) {
                    rows.push(line.clone());
                }
            }
        }
        rows
    }

    fn text_of(line: &Line<'static>) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    fn assert_incremental_matches_batch(syntect: &Syntect, info: &str, body: &str) {
        let mut fence = FenceLines::new(syntect, info);
        let mut incremental: Vec<Line<'static>> = Vec::new();
        let mut rest = body;
        while let Some(at) = rest.find('\n') {
            let (line, tail) = rest.split_at(at + 1);
            fence.feed_line(syntect, line);
            while let Some(assembled) = fence.take_line(anstyle::Style::new()) {
                incremental.push(assembled);
            }
            rest = tail;
        }
        if !rest.is_empty()
            && let Some(partial) = fence.partial_line(syntect, anstyle::Style::new(), rest)
        {
            incremental.push(partial);
        }
        let closed_body = if body.ends_with('\n') {
            body.to_string()
        } else {
            format!("{body}\n")
        };
        let batch = batch_body_lines(syntect, info, &closed_body);
        let inc_text: Vec<String> = incremental.iter().map(text_of).collect();
        let batch_text: Vec<String> = batch.iter().map(text_of).collect();
        assert_eq!(inc_text, batch_text, "line texts for {info} body {body:?}");
        for (index, (got, want)) in incremental.iter().zip(batch.iter()).enumerate() {
            assert_eq!(
                got.spans.len(),
                want.spans.len(),
                "span count of line {index} for {info} body {body:?}"
            );
            for (g, w) in got.spans.iter().zip(want.spans.iter()) {
                assert_eq!(g.content, w.content, "span text of line {index}");
                assert_eq!(g.style, w.style, "span style of line {index}");
            }
        }
    }

    #[test]
    fn rust_lines_compose_the_batch_rendering() {
        let syntect = test_syntect();
        assert_incremental_matches_batch(
            &syntect,
            "rust",
            "fn main() {\n    let x = 1;\n    println!(\"{x}\");\n}\n",
        );
    }

    #[test]
    fn multiline_constructs_keep_their_state() {
        let syntect = test_syntect();
        assert_incremental_matches_batch(
            &syntect,
            "rust",
            "/* outer\n   still comment */\nfn a() {}\nlet s = \"multi\nline\";\n",
        );
    }

    #[test]
    fn empty_lines_stay_rows() {
        let syntect = test_syntect();
        assert_incremental_matches_batch(&syntect, "rust", "fn a() {}\n\n\nfn b() {}\n");
    }

    #[test]
    fn an_unfinished_last_line_renders_like_the_closed_one() {
        let syntect = test_syntect();
        assert_incremental_matches_batch(&syntect, "rust", "fn a() {}\nfn b() {");
    }

    #[test]
    fn unknown_syntax_falls_back_to_plain_lines() {
        let syntect = test_syntect();
        let mut fence = FenceLines::new(&syntect, "definitely-not-a-language-xyz");
        assert!(!fence.highlighted());
        fence.feed_line(&syntect, "anything here\n");
        let line = fence.take_line(anstyle::Style::new()).expect("line");
        assert_eq!(text_of(&line), "anything here");
    }

    #[test]
    fn partial_highlighting_is_pure_across_calls() {
        // A partial line highlighted repeatedly, then finished, yields the
        // same line as one fed finished in a single step.
        let syntect = test_syntect();
        let mut fence = FenceLines::new(&syntect, "rust");
        for end in 1..="fn main() {".len() {
            let partial = &"fn main() {"[..end];
            assert!(
                fence
                    .partial_line(&syntect, anstyle::Style::new(), partial)
                    .is_some()
            );
        }
        fence.feed_line(&syntect, "fn main() {\n");
        let line = fence.take_line(anstyle::Style::new()).expect("line");
        assert_eq!(text_of(&line), "fn main() {");
    }
}
