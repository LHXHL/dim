//! Markdown for the transcript: the vendored `xai-grok-markdown` renderer
//! (pulldown-cmark + syntect, output as ratatui `Line`s) styled with the
//! scrollback palette, wrapped to the content width and converted to ANSI
//! strings the way the rest of the write path expects them.

use anstyle::{Color, RgbColor, Style};
use ratatui::style::{Color as TuiColor, Modifier, Style as TuiStyle};
use ratatui::text::Line;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;
use xai_grok_markdown::{
    FenceLines, MarkdownBuffers, MarkdownStyle, Syntect, render_markdown_ratatui_with_buffers_width,
};

use crate::ui::theme::ansi::{Spec, spec, tui_color};
use crate::ui::theme::{CodePalette, Palette, Theme};

/// Columns fenced code is drawn in from its fence.
const CODE_INDENT: usize = 4;

pub struct MarkdownRenderer {
    style: MarkdownStyle,
    syntect: std::rc::Rc<Syntect>,
    /// The body text colour; code and table rows draw uncoloured text so it
    /// is lifted off those rows after rendering (the renderer applies one
    /// default colour to every text span).
    text_soft: TuiColor,
    /// Colour of horizontal rules (the `faint` role).
    rule: TuiColor,
    /// Sources handed to `render`, in call order, for tests pinning what the
    /// write path chooses to render.
    #[cfg(test)]
    pub(crate) rendered: std::cell::RefCell<Vec<String>>,
}

/// `color` as a foreground style; `dim` is the faint attribute.
fn fg(color: &str) -> Style {
    match spec(color) {
        Some(Spec::Rgb(r, g, b)) => Style::new().fg_color(Some(Color::Rgb(RgbColor(r, g, b)))),
        Some(Spec::Slot(n)) => Style::new().fg_color(Some(Color::Ansi256(n.into()))),
        Some(Spec::Dim) => Style::new().dimmed(),
        Some(Spec::Default) | None => Style::new(),
    }
}

/// The role mapping onto the renderer's styles: a
/// blue (keybinding hue) first-level heading, highlighted second-level ones,
/// bold accent inline code, plain bullets, faint table rules with a divider
/// under every row, accent underlined links.
fn markdown_style(p: &Palette) -> MarkdownStyle {
    let heading_top = fg(&p.keybind).bold();
    let heading_accent = fg(&p.highlight).bold();
    let heading_plain = fg(&p.text).bold();
    let hidden = Style::new().dimmed().hidden();
    let marker = fg(&p.muted);
    MarkdownStyle {
        heading_inner: [
            heading_top,
            heading_accent,
            heading_plain,
            heading_plain,
            heading_plain,
            heading_plain,
        ],
        heading_outer: [hidden, hidden, marker, marker, marker, marker],
        strong_inner: Style::new().bold(),
        strong_outer: hidden,
        emphasis_inner: Style::new().italic(),
        emphasis_outer: hidden,
        strikethrough_inner: Style::new().strikethrough(),
        strikethrough_outer: hidden,
        inline_code_inner: fg(&p.accent).bold(),
        inline_code_outer: hidden,
        blockquote_outer: fg(&p.muted),
        task_checked: fg(&p.success),
        task_unchecked: fg(&p.muted),
        list_item: fg(&p.text),
        rule: fg(&p.faint),
        link_outer: fg(&p.muted),
        link_text: fg(&p.accent).underline(),
        link_url: fg(&p.muted),
        link_title: fg(&p.muted),
        code_outer: fg(&p.muted),
        code_language: fg(&p.faint),
        code_untagged: fg(&p.text_soft),
        code_background: Style::new(),
        table_outer: fg(&p.faint),
        text: fg(&p.text_soft),
        math: fg(&p.text_soft).italic(),
    }
}

/// xterm's default colours for the 16 palette slots.
const XTERM_SLOTS: [&str; 16] = [
    "#000000", "#cd0000", "#00cd00", "#cdcd00", "#0000ee", "#cd00cd", "#00cdcd", "#e5e5e5",
    "#7f7f7f", "#ff0000", "#00ff00", "#ffff00", "#5c5cff", "#ff00ff", "#00ffff", "#ffffff",
];

/// A syntax colour as the highlighter takes it. Palette slots go in as
/// xterm's colour for the slot, which the terminal-native syntax mode maps
/// back to the slot's hue (greys to the default foreground).
fn syntax_hex(color: &str) -> String {
    match spec(color) {
        Some(Spec::Slot(n)) if n < 16 => XTERM_SLOTS[n as usize].to_owned(),
        Some(Spec::Rgb(..)) => color.to_owned(),
        _ => XTERM_SLOTS[7].to_owned(),
    }
}

/// A minimal TextMate theme carrying the syntax roles of the code palette.
fn tm_theme(code: &CodePalette, text: &str) -> String {
    let text = &syntax_hex(text);
    let rule = |scope: &str, color: &str| {
        let color = syntax_hex(color);
        format!(
            "<dict><key>scope</key><string>{scope}</string><key>settings</key>\
             <dict><key>foreground</key><string>{color}</string></dict></dict>"
        )
    };
    let rules = [
        rule("comment, punctuation.definition.comment", &code.comment),
        rule(
            "keyword, storage, storage.type, keyword.control",
            &code.keyword,
        ),
        rule("keyword.operator", &code.operator),
        rule("string, punctuation.definition.string", &code.string),
        rule("constant.numeric", &code.number),
        rule(
            "constant, support.constant, variable.language",
            &code.constant,
        ),
        rule(
            "entity.name.function, support.function, meta.function-call",
            &code.func,
        ),
        rule(
            "entity.name.type, entity.name.class, support.type, support.class",
            &code.type_,
        ),
        rule("punctuation", &code.punctuation),
    ]
    .concat();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><dict>\
         <key>name</key><string>dim</string><key>settings</key><array>\
         <dict><key>settings</key><dict><key>foreground</key><string>{text}</string>\
         </dict></dict>{rules}</array></dict></plist>"
    )
}

impl Clone for MarkdownRenderer {
    fn clone(&self) -> Self {
        Self {
            style: self.style,
            syntect: self.syntect.clone(),
            text_soft: self.text_soft,
            rule: self.rule,
            #[cfg(test)]
            rendered: std::cell::RefCell::new(Vec::new()),
        }
    }
}

impl MarkdownRenderer {
    pub fn new(theme: &Theme) -> Self {
        let color = |spec: &str| tui_color(spec).unwrap_or(TuiColor::Reset);
        xai_grok_markdown::set_polarity_safe_syntax(theme.code.keyword.starts_with("ansi:"));
        Self {
            style: markdown_style(&theme.palette),
            syntect: std::rc::Rc::new(Syntect::new(
                tm_theme(&theme.code, &theme.palette.text_soft).as_bytes(),
            )),
            text_soft: color(&theme.palette.text_soft),
            rule: color(&theme.palette.faint),
            #[cfg(test)]
            rendered: std::cell::RefCell::new(Vec::new()),
        }
    }

    /// Renders `source` into rows of at most `content_width` cells, each
    /// prefixed with the reserved gutter blanks. Trailing blank rows are
    /// dropped (a committed chunk brings its own spacing).
    pub fn render(&self, source: &str, content_width: usize, gutter: usize) -> Vec<String> {
        #[cfg(test)]
        self.rendered.borrow_mut().push(source.to_owned());
        let width = content_width.max(1);
        let source = crate::ui::text::expand_tabs(source);
        let text = source.trim_end_matches('\n');
        let mut buffers = MarkdownBuffers::new();
        let (output, _) = render_markdown_ratatui_with_buffers_width(
            text,
            self.style,
            true,
            &mut buffers,
            Some(&self.syntect),
            Some(width),
        );
        let in_code = |index: usize| {
            output
                .code_blocks
                .iter()
                .any(|b| b.output_line_range.contains(&index))
        };
        let mut urls: Vec<String> = Vec::new();
        let pad = " ".repeat(gutter);
        let mut rows: Vec<String> = Vec::new();
        let mut fence: Option<usize> = None;
        for (index, line) in output.lines.iter().enumerate() {
            let code = in_code(index);
            let text_of: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
            let indent = text_of.len() - text_of.trim_start_matches(' ').len();
            if !code
                && ["```", "~~~"]
                    .iter()
                    .any(|f| text_of[indent..].starts_with(f))
            {
                fence = match fence {
                    Some(_) => None,
                    None => Some(indent),
                };
                continue;
            }
            let trimmed = text_of.trim_start();
            let table = trimmed.starts_with(['┌', '├', '└'])
                || (trimmed.starts_with('│') && trimmed.matches('│').count() >= 2);
            let is_rule = !code
                && !table
                && text_of.trim().chars().count() >= 3
                && text_of.trim().chars().all(|c| c == '─');

            if is_rule {
                let rule: Vec<Cell> = (0..width)
                    .map(|_| ("─".to_owned(), TuiStyle::default().fg(self.rule), 1, None))
                    .collect();
                rows.push(format!("{pad}{}", cells_to_ansi(&rule, &urls)));
                continue;
            }

            let mut cells = cells_of(line);
            attach_links(&mut cells, index, &output.hyperlinks, &mut urls);
            if code || table {
                for cell in &mut cells {
                    if cell.1.fg == Some(self.text_soft) || cell.1.fg == Some(TuiColor::Reset) {
                        cell.1.fg = None;
                    }
                    if table {
                        cell.1.add_modifier.remove(Modifier::DIM);
                    }
                }
                merge_neutral_gaps(&mut cells);
            } else {
                for cell in &mut cells {
                    if matches!(cell.1.fg, None | Some(TuiColor::Reset)) && cell.0 != " " {
                        cell.1.fg = Some(self.text_soft);
                    }
                }
            }
            if code {
                let indent = fence.unwrap_or(0) + CODE_INDENT;
                let lead = " ".repeat(indent);
                let skip = cells
                    .iter()
                    .take(indent - CODE_INDENT)
                    .take_while(|cell| cell.0 == " ")
                    .count();
                let body_width = width.saturating_sub(indent).max(1);
                for wrapped in wrap_cells_row(&cells[skip..], body_width, true) {
                    rows.push(format!("{pad}{lead}{}", cells_to_ansi(&wrapped, &urls)));
                }
                continue;
            }
            if table {
                for cell in &mut cells {
                    if let Some(round) = match cell.0.as_str() {
                        "┌" => Some("╭"),
                        "┐" => Some("╮"),
                        "└" => Some("╰"),
                        "┘" => Some("╯"),
                        _ => None,
                    } {
                        cell.0 = round.to_owned();
                    }
                }
            } else if let Some(marker) = cells.iter().position(|cell| cell.0 != " ")
                && cells[marker].0 == "•"
                && cells.get(marker + 1).is_some_and(|cell| cell.0 == " ")
            {
                cells[marker].0 = "-".to_owned();
            }
            for wrapped in wrap_cells_row(&cells, width, false) {
                rows.push(format!("{pad}{}", cells_to_ansi(&wrapped, &urls)));
            }
        }
        while rows.last().is_some_and(|row| row.trim().is_empty()) {
            rows.pop();
        }
        rows
    }
}

/// How a fence marker line is treated once pulldown-cmark accepts it: the
/// info string and the indentation CommonMark strips from the body.
///
/// Mirrors the subset of the CommonMark fence rule the streaming planner
/// relies on: the opener has at most three leading spaces, a backtick fence's
/// info string carries no backtick, and body lines drop up to the opener's
/// indentation before the parser sees them.
pub struct FenceOpen {
    pub info: String,
    strip: usize,
}

impl FenceOpen {
    /// The opener of the fence `line` (a raw source line, without its
    /// newline) starts, or `None` when the line is not a valid opener and
    /// pulldown-cmark would read it as plain paragraph text.
    pub fn parse(line: &str) -> Option<Self> {
        let stripped = line.trim_start_matches(' ');
        let leading = line.len() - stripped.len();
        if leading > 3 {
            return None;
        }
        let backticks = stripped.bytes().take_while(|&b| b == b'`').count();
        let tildes = stripped.bytes().take_while(|&b| b == b'~').count();
        let run = if backticks >= 3 {
            backticks
        } else if tildes >= 3 {
            tildes
        } else {
            return None;
        };
        let info = stripped[run..].trim().to_owned();
        if stripped.starts_with('`') && info.contains('`') {
            return None;
        }
        Some(Self {
            info,
            strip: leading,
        })
    }
}

/// The rows of a code fence whose source arrives line by line.
///
/// A machine mirrors what one batch render of the closed fence produces,
/// fed incrementally: `feed_line` takes each finished source line of the
/// fence window exactly once, opener first; `drain_committed` yields the
/// rows stable enough for scrollback (the last row of the youngest finished
/// line and trailing blanks stay back, the way the batch render's trimming
/// and the planner's open-fence rule hold them back); `tail` is what the
/// live region draws underneath; `finish` is the rest of the rows once the
/// fence's window ends.
///
/// Everything a machine emits is bounded by the rows themselves: it never
/// needs the fence's source a second time, so implementations keep no copy
/// of it.
pub trait FenceMachine {
    /// Feed one finished (newline-terminated) line of the fence window.
    /// The first line fed is the opener.
    fn feed_line(&mut self, line: &str);
    /// Returns the machine to where it stood before the youngest body line
    /// fed: the width-independent highlight state rewinds, the line's rows
    /// drop, and the line can be fed again. Everything older stays — the
    /// machine never re-reads the source of lines whose rows already
    /// committed, and a width change or a retracted tail re-feeds only the
    /// lines the committed watermark does not cover.
    fn rewind(&mut self);
    /// Lays future rows out at `width` instead: the source state is
    /// width-independent, so after a rewind the same lines feed again and
    /// wrap for the new width without re-reading committed source.
    fn resized(&mut self, width: usize);
    /// Rows stable enough for scrollback, in order, each exactly once, and
    /// how many of the fed lines they cover. Rows release whole lines at a
    /// time so the caller can advance the committed-source watermark in
    /// lockstep with the rows it writes: scrollback never holds a row whose
    /// source is still unconsumed, and a resize replays the same split
    /// without repeating or losing a row.
    fn drain_committed(&mut self) -> (Vec<String>, usize);
    /// The rows the live region shows under the committed ones, ending with
    /// the unfinished trailing line `partial` laid out the same way.
    fn tail(&mut self, partial: &str) -> Vec<String>;
    /// Every row after the committed ones once the fence's window ends:
    /// held-back rows, the body of `remainder` (everything not yet fed,
    /// including the closing fence line and any trailing partial line) and
    /// the closing rows, in the shape the batch render of the whole window
    /// gives them.
    fn finish(&mut self, remainder: &str) -> Vec<String>;
}

/// Builds the machine of one fence window from its opener line (without the
/// newline) at a content width, or `None` when the renderer draws this fence
/// in a shape lines do not compose into (an opener pulldown-cmark would not
/// accept): the planner falls back to rendering the window whole.
pub type FenceFactory = dyn Fn(&str, usize) -> Option<Box<dyn FenceMachine>>;

/// The ANSI rows of one open fence, committed line by line as they finish.
///
/// The batch path re-renders the fence's whole source on every frame, which
/// costs O(lines^2) over a stream. This machine instead strips the body
/// indentation the way pulldown-cmark does and feeds each finished source
/// line once into syntect's resumable state (via [`FenceLines`]), reusing the
/// same post-processing `render` applies to every code row, so a committed
/// row is byte-identical to the row the batch render of the closed fence
/// produces for it. The byte-identity tests at the bottom of this file pin
/// that contract.
///
/// Row timing matches the open-fence commit rule of `stream.rs`: the last
/// row of the youngest finished line (and trailing blank rows, which `render`
/// trims away) stay uncommitted until another row lands behind them; they are
/// what [`tail`](Self::tail) shows live. The opener line itself renders
/// nothing in pretty mode, so it is fed and dropped.
pub struct OpenFenceRows {
    lines: FenceLines,
    syntect: std::rc::Rc<Syntect>,
    width: usize,
    strip: usize,
    /// The opener's marker run length and character, for recognizing the
    /// closing fence among the remainder's lines.
    run: usize,
    marker: u8,
    text_soft: TuiColor,
    /// The style the batch renderer gives untagged code (its foreground is
    /// stripped below the same way, its DIM effect surviving).
    untagged: anstyle::Style,
    /// Destinations of the rows' OSC 8 links, deduplicated in encounter
    /// order the way `render`'s per-call table is.
    urls: Vec<String>,
    /// How many link destinations the lines before the youngest fed one
    /// registered: rewinding truncates `urls` back here, so a line fed again
    /// does not register its links twice.
    urls_before_youngest: usize,
    /// Rows assembled but not yet committed or drained, in order.
    pending: std::collections::VecDeque<String>,
    /// How many rows of `pending` each fed line produced, oldest first. The
    /// sum is always `pending.len()`; rows release whole lines at a time, so
    /// the stream watermark can advance by exactly the lines whose rows went
    /// out — scrollback then never holds a row whose source is unconsumed.
    line_rows: std::collections::VecDeque<usize>,
    /// False until the opener line has been fed.
    opened: bool,
}

impl OpenFenceRows {
    /// The machine of one fence window, or `None` when `opener` is not a
    /// fence opener pulldown-cmark would accept (over-indented, or a
    /// backtick fence whose info string carries a backtick): such a window
    /// is paragraph text to the batch renderer, so lines cannot compose it.
    pub fn new(renderer: &MarkdownRenderer, opener: &str, width: usize) -> Option<Self> {
        let open = FenceOpen::parse(opener)?;
        let marker = if opener.trim_start_matches(' ').starts_with('`') {
            b'`'
        } else {
            b'~'
        };
        let run = opener
            .trim_start_matches(' ')
            .bytes()
            .take_while(|&b| b == marker)
            .count();
        Some(Self {
            lines: FenceLines::new(&renderer.syntect, &open.info),
            syntect: renderer.syntect.clone(),
            width: width.max(1),
            strip: open.strip,
            run,
            marker,
            text_soft: renderer.text_soft,
            untagged: xai_grok_markdown::merge_styles([
                Some(renderer.style.code_outer),
                Some(renderer.style.code_untagged),
            ]),
            urls: Vec::new(),
            urls_before_youngest: 0,
            pending: std::collections::VecDeque::new(),
            line_rows: std::collections::VecDeque::new(),
            opened: false,
        })
    }

    /// `line` without the body indentation CommonMark strips (up to the
    /// opener's own indentation, and only spaces).
    fn deindent<'b>(&self, line: &'b str) -> &'b str {
        let mut rest = line;
        for _ in 0..self.strip {
            let Some(after) = rest.strip_prefix(' ') else {
                break;
            };
            rest = after;
        }
        rest
    }

    /// Whether `line` (without its newline) closes the fence: only the
    /// opener's marker, at least as many of it, then blanks.
    fn is_closer(&self, line: &str) -> bool {
        let stripped = line.trim_start_matches(' ');
        let count = stripped.bytes().take_while(|&b| b == self.marker).count();
        count >= self.run && stripped[count..].trim().is_empty()
    }

    /// The post-processing `render` applies to one code row: plain-URL OSC 8
    /// links, the default text colour lifted off, neutral gaps merged, then
    /// hard-wrapped under the code indent.
    fn rows_of(&mut self, line: Line<'static>) -> Vec<String> {
        let mut cells = cells_of(&line);
        if !cells.is_empty() {
            let text: String = cells.iter().map(|cell| cell.0.as_str()).collect();
            for (range, url) in xai_grok_markdown::plain_links_in_line(&text) {
                let target = xai_grok_markdown::HyperlinkTarget {
                    line_index: 0,
                    column_range: range,
                    url,
                    id: 0,
                };
                attach_links(&mut cells, 0, &[target], &mut self.urls);
            }
        }
        for cell in &mut cells {
            if cell.1.fg == Some(self.text_soft) || cell.1.fg == Some(TuiColor::Reset) {
                cell.1.fg = None;
            }
        }
        merge_neutral_gaps(&mut cells);
        // The batch render indents a code row by the fence opener's own
        // indentation plus the code indent; the machine strips that much
        // indentation off the body lines instead, so the two meet here.
        let indent = self.strip + CODE_INDENT;
        let body_width = self.width.saturating_sub(indent).max(1);
        let lead = " ".repeat(indent);
        wrap_cells_row(&cells, body_width, true)
            .into_iter()
            .map(|wrapped| format!("{lead}{}", cells_to_ansi(&wrapped, &self.urls)))
            .collect()
    }

    /// The rows of the trailing partial line, laid out the same way.
    fn partial_rows(&mut self, partial: &str) -> Vec<String> {
        let expanded = crate::ui::text::expand_tabs(partial);
        let partial = self.deindent(&expanded);
        if partial.is_empty() {
            return Vec::new();
        }
        let assembled = if self.lines.plain() {
            self.lines.partial_line_unstyled(
                &self.syntect,
                anstyle::Style::new(),
                self.untagged,
                partial,
            )
        } else {
            self.lines
                .partial_line(&self.syntect, anstyle::Style::new(), partial)
        };
        let Some(assembled) = assembled else {
            return Vec::new();
        };
        self.rows_of(assembled)
    }

    /// Feeds one finished body line through the highlighter. Tabs expand as
    /// in the batch input, then the body indentation comes off.
    fn feed_body_line(&mut self, line: &str) {
        let without_newline = line.strip_suffix('\n').unwrap_or(line);
        let expanded = crate::ui::text::expand_tabs(without_newline);
        let stripped = self.deindent(&expanded);
        self.urls_before_youngest = self.urls.len();
        self.lines
            .feed_line(&self.syntect, &format!("{stripped}\n"));
        loop {
            let assembled = if self.lines.plain() {
                self.lines
                    .take_line_unstyled(anstyle::Style::new(), self.untagged)
            } else {
                self.lines.take_line(anstyle::Style::new())
            };
            let Some(assembled) = assembled else { break };
            let rows = self.rows_of(assembled);
            self.line_rows.push_back(rows.len());
            self.pending.extend(rows);
        }
    }

    /// Feeds one finished line of the window. The opener produces no rows.
    fn feed_window_line(&mut self, line: &str) {
        if !self.opened {
            self.opened = true;
            return;
        }
        self.feed_body_line(line);
    }
}

impl FenceMachine for OpenFenceRows {
    fn feed_line(&mut self, line: &str) {
        self.feed_window_line(line);
    }

    /// Rewinds the highlight state, the link table and the rows of the
    /// youngest body line fed, so it and anything after it can be fed again.
    /// Lines whose rows already committed are never re-read: the rewind
    /// stops at the youngest fed line, which the drain always holds back.
    fn rewind(&mut self) {
        self.lines.rewind();
        self.urls.truncate(self.urls_before_youngest);
        if let Some(count) = self.line_rows.pop_back() {
            let drop = count.min(self.pending.len());
            self.pending.truncate(self.pending.len() - drop);
        }
    }

    fn resized(&mut self, width: usize) {
        self.width = width.max(1);
    }

    /// The rows of every finished line but the youngest. Rows release
    /// whole lines at a time and the youngest stays back until the next
    /// line completes, so the stream watermark always ends one finished
    /// line short of everything fed: the closing frame still meets the
    /// machine (its lines commit through `finish`), scrollback never holds
    /// a row whose source the watermark has not covered, and trailing blank
    /// rows the batch render trims away stay live instead of committing.
    fn drain_committed(&mut self) -> (Vec<String>, usize) {
        if self.line_rows.len() <= 1 {
            return (Vec::new(), 0);
        }
        let lines = self.line_rows.len() - 1;
        let count: usize = self.line_rows.drain(..lines).sum();
        (self.pending.drain(..count).collect(), lines)
    }

    /// The live rows after everything committed: the held-back row, trailing
    /// blanks, and the unfinished trailing line laid out the same way.
    fn tail(&mut self, partial: &str) -> Vec<String> {
        let mut rows: Vec<String> = self.pending.iter().cloned().collect();
        rows.extend(self.partial_rows(partial));
        rows
    }

    /// Every row after the committed ones once the window ends: the body
    /// lines of `remainder` up to the closing fence fed through the
    /// highlighter, then all held-back rows plus the trailing partial line.
    /// The closing fence itself renders nothing in pretty mode. Row
    /// composition is byte-identical to the batch render of the closed
    /// fence's window.
    fn finish(&mut self, remainder: &str) -> Vec<String> {
        let mut rest = remainder;
        let mut closed = false;
        while let Some(at) = rest.find('\n') {
            let (line, tail) = rest.split_at(at + 1);
            if self.is_closer(line.trim_end_matches('\n')) {
                rest = tail;
                closed = true;
                break;
            }
            self.feed_window_line(line);
            rest = tail;
        }
        // Anything left without a newline is the fence's unfinished last
        // line; after a closing fence the window is over and nothing follows.
        let partial = if closed { "" } else { rest };
        let mut out: Vec<String> = self.pending.drain(..).collect();
        self.line_rows.clear();
        if self.opened {
            out.extend(self.partial_rows(partial));
        }
        // The batch render trims trailing blank rows of the block.
        while out.last().is_some_and(|row| row.trim().is_empty()) {
            out.pop();
        }
        out
    }
}

/// One cell of a wrapped line: a grapheme cluster, its style, its width and
/// the index of the hyperlink target it belongs to.
pub type Cell = (String, TuiStyle, usize, Option<usize>);

fn cells_of(line: &Line<'_>) -> Vec<Cell> {
    let mut cells = Vec::new();
    for span in &line.spans {
        let style = line.style.patch(span.style);
        for cluster in span.content.graphemes(true) {
            let width = UnicodeWidthStr::width(cluster);
            cells.push((cluster.to_owned(), style, width, None));
        }
    }
    cells
}

/// Only these schemes become OSC 8 links; anything else keeps the visible
/// ` (destination)` so it is not silently dropped.
pub(crate) fn linkable(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("mailto:")
}

fn attach_links(
    cells: &mut Vec<Cell>,
    line_index: usize,
    targets: &[xai_grok_markdown::HyperlinkTarget],
    urls: &mut Vec<String>,
) {
    let mut starts: Vec<usize> = Vec::new();
    let mut column = 0;
    for cell in cells.iter() {
        starts.push(column);
        column += cell.2;
    }
    let mut linked: Vec<(usize, usize)> = Vec::new();
    for target in targets.iter().filter(|t| t.line_index == line_index) {
        if !linkable(&target.url) {
            continue;
        }
        let slot = match urls.iter().position(|u| *u == target.url) {
            Some(i) => i,
            None => {
                urls.push(target.url.clone());
                urls.len() - 1
            }
        };
        let mut last_end: Option<usize> = None;
        for (i, cell) in cells.iter_mut().enumerate() {
            if cell.2 > 0 && target.column_range.contains(&starts[i]) {
                cell.3 = Some(slot);
                last_end = Some(i + 1);
            }
        }
        if let Some(end) = last_end {
            linked.push((slot, end));
        }
    }
    linked.sort_by_key(|(_, end)| std::cmp::Reverse(*end));
    for (slot, end) in linked {
        let suffix = format!(" ({})", urls[slot]);
        let tail: String = cells[end.min(cells.len())..]
            .iter()
            .map(|c| c.0.as_str())
            .collect();
        if tail.starts_with(&suffix) {
            let drop = suffix.graphemes(true).count();
            cells.drain(end..end + drop);
        }
    }
}

/// A run of plain spaces between two cells of the same colour takes that
/// colour, so `export const` reads as one styled run.
fn merge_neutral_gaps(cells: &mut [Cell]) {
    for i in 1..cells.len().saturating_sub(1) {
        let blank = cells[i].0 == " " && cells[i].1.fg.is_none();
        if blank && cells[i - 1].1.fg.is_some() && cells[i - 1].1.fg == cells[i + 1].1.fg {
            cells[i].1.fg = cells[i - 1].1.fg;
        }
    }
}

/// Hanging indent of a wrapped row: under a numbered list marker or a quote
/// bar. A `-` item continues at its margin.
fn hanging_indent(cells: &[Cell]) -> usize {
    let text: String = cells.iter().map(|c| c.0.as_str()).collect();
    let leading = text.len() - text.trim_start_matches(' ').len();
    let mut indent = leading;
    let mut remaining = &text[leading..];
    while let Some(after) = remaining.strip_prefix("│ ") {
        indent += 2;
        remaining = after;
    }
    let digits = remaining.bytes().take_while(u8::is_ascii_digit).count();
    let number =
        (digits > 0 && digits <= 9 && remaining[digits..].starts_with(". ")).then_some(digits + 2);
    indent + number.unwrap_or(0)
}

/// Word wrap of one logical row (port of `wrapAnsiWords` + `layoutBlock`):
/// runs of spaces are kept except at a break, a word longer than the row is
/// cut by display width, and every row after the first starts with the hang.
fn wrap_cells_row(cells: &[Cell], width: usize, code: bool) -> Vec<Vec<Cell>> {
    let total: usize = cells.iter().map(|c| c.2).sum();
    if total <= width {
        return vec![cells.to_vec()];
    }
    let hang = if code { 0 } else { hanging_indent(cells) };
    let hang = hang.min(width.saturating_sub(1));
    let first_width = width.max(1);
    let cont_width = width.saturating_sub(hang).max(1);

    let mut rows: Vec<Vec<Cell>> = Vec::new();
    let mut row: Vec<Cell> = Vec::new();
    let mut row_width = 0usize;
    let mut word: Vec<Cell> = Vec::new();
    let mut word_width = 0usize;
    let mut gap: Vec<Cell> = Vec::new();

    macro_rules! budget {
        () => {
            if rows.is_empty() {
                first_width
            } else {
                cont_width
            }
        };
    }
    macro_rules! flush_row {
        () => {{
            rows.push(std::mem::take(&mut row));
            row_width = 0;
            gap.clear();
        }};
    }
    macro_rules! flush_word {
        () => {{
            if !word.is_empty() {
                if row_width > 0 && row_width + gap.len() + word_width > budget!() {
                    flush_row!();
                }
                if !gap.is_empty() && (row_width > 0 || rows.is_empty()) {
                    row_width += gap.len();
                    row.append(&mut gap);
                }
                gap.clear();
                while word_width > budget!() {
                    let room = budget!().saturating_sub(row_width);
                    let mut used = 0;
                    let mut take = 0;
                    while take < word.len() && used + word[take].2 <= room {
                        used += word[take].2;
                        take += 1;
                    }
                    if take == 0 {
                        break;
                    }
                    row.extend(word.drain(..take));
                    word_width -= used;
                    flush_row!();
                }
                row_width += word_width;
                row.append(&mut word);
                word_width = 0;
            }
        }};
    }

    for cell in cells.iter().map(Some).chain([None]) {
        match cell {
            Some(cell) if cell.0 != " " => {
                word_width += cell.2;
                word.push(cell.clone());
            }
            _ => {
                flush_word!();
                gap.extend(cell.cloned());
            }
        }
    }
    rows.push(row);

    for (index, row) in rows.iter_mut().enumerate() {
        if index == 0 || hang == 0 {
            continue;
        }
        let style = row.first().map(|c| c.1).unwrap_or_default();
        let mut prefixed: Vec<Cell> = (0..hang)
            .map(|_| (" ".to_owned(), style, 1, None))
            .collect();
        prefixed.append(row);
        *row = prefixed;
    }
    rows
}

fn color_code(color: TuiColor, background: bool) -> Option<String> {
    let base = if background { 40 } else { 30 };
    Some(match color {
        TuiColor::Reset => return None,
        TuiColor::Rgb(r, g, b) => format!("{};2;{r};{g};{b}", if background { 48 } else { 38 }),
        TuiColor::Indexed(n @ 0..=7) => format!("{}", base + n as u32),
        TuiColor::Indexed(n @ 8..=15) => format!("{}", base + 60 + n as u32 - 8),
        TuiColor::Indexed(n) => format!("{};5;{n}", if background { 48 } else { 38 }),
        TuiColor::Black => format!("{base}"),
        TuiColor::Red => format!("{}", base + 1),
        TuiColor::Green => format!("{}", base + 2),
        TuiColor::Yellow => format!("{}", base + 3),
        TuiColor::Blue => format!("{}", base + 4),
        TuiColor::Magenta => format!("{}", base + 5),
        TuiColor::Cyan => format!("{}", base + 6),
        TuiColor::Gray => format!("{}", base + 7),
        TuiColor::DarkGray => format!("{}", base + 60),
        TuiColor::LightRed => format!("{}", base + 61),
        TuiColor::LightGreen => format!("{}", base + 62),
        TuiColor::LightYellow => format!("{}", base + 63),
        TuiColor::LightBlue => format!("{}", base + 64),
        TuiColor::LightMagenta => format!("{}", base + 65),
        TuiColor::LightCyan => format!("{}", base + 66),
        TuiColor::White => format!("{}", base + 67),
    })
}

fn sgr(style: &TuiStyle) -> Option<String> {
    let mut codes: Vec<String> = Vec::new();
    let m = style.add_modifier;
    for (flag, code) in [
        (Modifier::BOLD, "1"),
        (Modifier::DIM, "2"),
        (Modifier::ITALIC, "3"),
        (Modifier::UNDERLINED, "4"),
        (Modifier::REVERSED, "7"),
        (Modifier::CROSSED_OUT, "9"),
    ] {
        if m.contains(flag) {
            codes.push(code.into());
        }
    }
    if let Some(code) = style.fg.and_then(|c| color_code(c, false)) {
        codes.push(code);
    }
    if let Some(code) = style.bg.and_then(|c| color_code(c, true)) {
        codes.push(code);
    }
    (!codes.is_empty()).then(|| codes.join(";"))
}

/// One ANSI string for a row: every styled run is `SGR text SGR 0`, with the
/// codes in the order the rest of the transcript uses (bold, dim, italic,
/// underline, strikethrough, then colours), and link text wrapped in OSC 8.
pub fn cells_to_ansi(cells: &[Cell], urls: &[String]) -> String {
    let mut out = String::new();
    let mut index = 0;
    while index < cells.len() {
        let link = cells[index].3;
        let mut end = index;
        while end < cells.len() && cells[end].3 == link {
            end += 1;
        }
        if let Some(url) = link.and_then(|i| urls.get(i)) {
            out.push_str(&format!(
                "\x1b]8;;{}\x1b\\",
                url.replace(char::is_control, "")
            ));
        }
        let mut run_start = index;
        while run_start < end {
            let style = cells[run_start].1;
            let mut run_end = run_start;
            while run_end < end && cells[run_end].1 == style {
                run_end += 1;
            }
            let text: String = cells[run_start..run_end]
                .iter()
                .map(|c| c.0.as_str())
                .collect();
            match sgr(&style) {
                Some(codes) => out.push_str(&format!("\x1b[{codes}m{text}\x1b[0m")),
                None => out.push_str(&text),
            }
            run_start = run_end;
        }
        if link.is_some() {
            out.push_str("\x1b]8;;\x1b\\");
        }
        index = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::theme::{Appearance, ColorMode};

    fn renderer() -> MarkdownRenderer {
        MarkdownRenderer::new(&Theme::system(ColorMode::TrueColor, Appearance::Dark, None))
    }

    /// The visible text of rows: CSI sequences and OSC strings (BEL- or
    /// ST-terminated, as OSC 8 links use) are dropped.
    fn plain(rows: &[String]) -> Vec<String> {
        rows.iter()
            .map(|r| {
                let mut out = String::new();
                let mut chars = r.chars().peekable();
                while let Some(c) = chars.next() {
                    if c != '\x1b' {
                        out.push(c);
                        continue;
                    }
                    match chars.peek() {
                        Some(']') => {
                            chars.next();
                            while let Some(n) = chars.next() {
                                if n == '\x07' {
                                    break;
                                }
                                if n == '\x1b' {
                                    chars.next();
                                    break;
                                }
                            }
                        }
                        _ => {
                            for n in chars.by_ref() {
                                if n.is_ascii_alphabetic() {
                                    break;
                                }
                            }
                        }
                    }
                }
                out
            })
            .collect()
    }

    #[test]
    fn long_paragraphs_wrap_on_words_within_the_width() {
        let rows =
            plain(&renderer().render("one two three four five six seven eight nine ten", 20, 0));
        assert!(rows.len() > 1);
        assert!(
            rows.iter()
                .all(|r| UnicodeWidthStr::width(r.as_str()) <= 20),
            "{rows:?}"
        );
        assert_eq!(
            rows.join(" "),
            "one two three four five six seven eight nine ten"
        );
    }

    #[test]
    fn quoted_text_keeps_the_body_colour_and_is_not_mistaken_for_a_table() {
        let rows = renderer().render("> quoted line\n> more", 40, 0);
        assert!(rows[0].contains("quoted line"));
        assert!(rows[0].contains(" quoted line"), "{:?}", rows[0]);
        assert!(!rows[0].contains("\x1b[2mquoted"), "{:?}", rows[0]);
    }

    #[test]
    fn list_items_keep_amps_dash_and_wrap_to_the_margin() {
        let rows = plain(&renderer().render(
            "- alpha beta gamma delta epsilon zeta eta theta iota",
            20,
            0,
        ));
        assert!(rows[0].starts_with("- alpha"));
        assert!(!rows[1].starts_with(' '), "{rows:?}");
    }

    #[test]
    fn tab_indented_code_keeps_its_indentation() {
        let rows = plain(&renderer().render(
            "```go\nfunc fib(n int) int {\n\ta, b := 0, 1\n\tfor i := 0; i < n; i++ {\n\t\ta, b = b, a+b\n\t}\n}\n```",
            60,
            0,
        ));
        assert_eq!(rows[1], "        a, b := 0, 1", "{rows:?}");
        assert_eq!(rows[3], "            a, b = b, a+b", "{rows:?}");
    }

    #[test]
    fn code_rows_wrap_hard_under_their_indent() {
        let rows = plain(&renderer().render("```\nabcdefghijklmnopqrstuvwxyz\n```", 10, 0));
        assert_eq!(rows[0], "    abcdef");
        assert!(rows[1].starts_with("    ghi"), "{rows:?}");
    }

    #[test]
    fn styled_runs_are_closed_and_do_not_leak() {
        let rows = renderer().render("a **bold** word", 40, 0);
        assert!(rows[0].contains("\x1b[1m"), "{:?}", rows[0]);
        assert!(rows[0].matches("\x1b[0m").count() >= 1);
        let tail = rows[0].rsplit("\x1b[0m").next().unwrap();
        assert!(!tail.contains('\x1b'), "{:?}", rows[0]);
    }

    #[test]
    fn fenced_code_is_indented_without_its_fences() {
        let rows = plain(&renderer().render("```rust\nlet x = 1;\n```", 40, 0));
        assert_eq!(rows, vec!["    let x = 1;"]);
    }

    #[test]
    fn inline_code_drops_its_backticks() {
        let rows = plain(&renderer().render("use `code` here", 40, 0));
        assert_eq!(rows, vec!["use code here"]);
    }

    /// Link targets are positioned in the rendered line before the visible
    /// ` (url)` suffixes are removed, so two links with leading text keep
    /// their own OSC 8 spans.
    #[test]
    fn links_show_their_text_and_carry_the_url_as_an_osc8_link() {
        let raw = renderer().render("[site](https://example.com)", 40, 0);
        assert_eq!(plain(&raw), vec!["site"]);
        assert!(
            raw[0].starts_with("\x1b]8;;https://example.com\x1b\\"),
            "{:?}",
            raw[0]
        );
        let raw = renderer().render(
            "see [a](https://a.example) and [b](https://b.example)",
            80,
            0,
        );
        assert_eq!(plain(&raw), vec!["see a and b"]);
        let linked_text = |url: &str| {
            let open = format!("\x1b]8;;{url}\x1b\\");
            let rest = &raw[0][raw[0].find(&open).expect(url) + open.len()..];
            let close = rest.find("\x1b]8;;\x1b\\").expect("link close");
            crate::ui::render::panel::strip_escapes(&rest[..close])
        };
        assert_eq!(linked_text("https://a.example"), "a");
        assert_eq!(linked_text("https://b.example"), "b");
    }

    #[test]
    fn task_items_keep_the_marker_and_the_box() {
        let rows = plain(&renderer().render("- [x] done\n- [ ] todo", 40, 0));
        assert_eq!(rows, vec!["- [x] done", "- [ ] todo"]);
    }

    #[test]
    fn strikethrough_drops_its_markers() {
        let rows = plain(&renderer().render("~~gone~~", 40, 0));
        assert_eq!(rows, vec!["gone"]);
    }

    #[test]
    fn any_markdown_at_any_width_lays_out_without_panicking() {
        let r = renderer();
        let pieces = [
            "# Heading",
            "plain words that wrap",
            "- item\n  - nested",
            "1. one\n2. two",
            "```rust\nfn main() {}\n\tlet x = 1;\n```",
            "```mermaid\ngraph TD; A-->B\n```",
            "| a | b |\n|---|---|\n| 中文 | 👨\u{200d}👩\u{200d}👧 |",
            "> quote",
            "[link](https://e.x)",
            "`code`",
            "**bold** _it_ ~~s~~",
            "---",
            "\t\ttabs",
            "",
            "  ",
            "a\u{301}e\u{301}",
            "```\nunclosed fence",
            "https://example.com/very/long/path/that/does/not/break",
        ];
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        for _ in 0..2000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let count = 1 + (state % 4) as usize;
            let source: Vec<&str> = (0..count)
                .map(|k| pieces[((state >> (k * 8)) as usize) % pieces.len()])
                .collect();
            let source = source.join("\n\n");
            for width in [0, 1, 2, 3, 5, 8, 13, 40] {
                for gutter in [0, 2] {
                    let _ = r.render(&source, width, gutter);
                }
            }
        }
    }
    /// The outcome of streaming `window` through an open-fence machine the
    /// way the stream planner feeds it: finished body lines go through
    /// `feed_line`, the tail (closing fence or an unfinished line) through
    /// `finish`.
    fn machine_rows(renderer: &MarkdownRenderer, window: &str, width: usize) -> Vec<String> {
        use crate::ui::render::markdown::FenceMachine;
        let opener = window.split('\n').next().unwrap_or(window);
        let mut machine =
            OpenFenceRows::new(renderer, opener, width).expect("opener opens a machine");
        // Finished lines are fed one at a time; the closer (or the end of
        // the window) starts the remainder `finish` sees. The opener itself
        // would read as a closer, so the scan starts after it.
        let mut rest = window;
        let mut remainder = window;
        let mut first = true;
        while let Some(at) = rest.find('\n') {
            let (line, tail) = rest.split_at(at + 1);
            remainder = rest;
            if !first && machine.is_closer(line.trim_end_matches('\n')) {
                break;
            }
            first = false;
            machine.feed_line(line);
            rest = tail;
            remainder = rest;
        }
        machine.finish(remainder)
    }

    #[test]
    fn fence_machine_rows_match_the_batch_rendering() {
        let renderer = renderer();
        let cases: Vec<&str> = vec![
            "```rust\nfn a() {}\nfn b() {}\n",
            "```rust\nfn a() {}\n\nfn b() {}\n",
            "```rust\nfn a() {}\n  \nfn b() {}\n",
            "```rust\nfn a() {}\n",
            "  ```rust\n  fn indented() {}\nfn top_level() {}\n",
            "```\nplain untagged\n  kept indent\n",
            "```yaml\nkey:\n  nested: true\n",
            "```rust\n\tlet tabbed = 1;\n",
        ];
        for window in cases {
            for width in [12usize, 40, 80] {
                let batch = renderer.render(&format!("{window}```"), width, 0);
                let streamed = machine_rows(&renderer, window, width);
                assert_eq!(streamed, batch, "width {width} window {window:?}");
            }
        }
    }

    #[test]
    fn fence_machine_committed_prefix_matches_the_batch_rendering() {
        // Rows committed mid-stream (drained before the fence closes) are a
        // prefix of the final outcome, so scrollback never repeats a row.
        let renderer = renderer();
        let window = "```rust\nfn a() {}\nfn b() {}\nfn c() {}\n";
        let width = 40;
        use crate::ui::render::markdown::FenceMachine;
        let mut machine = OpenFenceRows::new(&renderer, "```rust", width).expect("machine");
        let mut committed: Vec<String> = Vec::new();
        machine.feed_line("```rust\n");
        machine.feed_line("fn a() {}\n");
        committed.extend(machine.drain_committed().0);
        machine.feed_line("fn b() {}\n");
        committed.extend(machine.drain_committed().0);
        machine.feed_line("fn c() {}\n");
        committed.extend(machine.drain_committed().0);
        committed.extend(machine.finish("```\n"));
        assert_eq!(
            committed,
            renderer.render(&format!("{window}```"), width, 0)
        );
    }

    #[test]
    fn fence_machine_tail_recovers_when_the_width_changes() {
        // A rebuild (resize) replays the finished lines into a new machine;
        // the outcome matches a batch render at the new width.
        let renderer = renderer();
        let window = "```rust\nfn alpha() {}\nfn beta() {}\n";
        use crate::ui::render::markdown::FenceMachine;
        let mut narrow = OpenFenceRows::new(&renderer, "```rust", 20).expect("machine");
        for line in window.split_inclusive('\n') {
            narrow.feed_line(line);
        }
        let rows: Vec<String> = narrow.finish("```\n");
        assert_eq!(rows, renderer.render(&format!("{window}```"), 20, 0));
        let mut wide = OpenFenceRows::new(&renderer, "```rust", 80).expect("machine");
        for line in window.split_inclusive('\n') {
            wide.feed_line(line);
        }
        let rows: Vec<String> = wide.finish("```\n");
        assert_eq!(rows, renderer.render(&format!("{window}```"), 80, 0));
    }
}
