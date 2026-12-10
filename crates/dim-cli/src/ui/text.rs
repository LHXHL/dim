use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub fn gutter_width(width: usize) -> usize {
    if width < 40 { 1 } else { 2 }
}

pub const USER_MARK: &str = "\u{2503}";
pub const ASSISTANT_MARK: &str = "\u{25c6}";
pub const THINKING_BAR: &str = "\u{2502}";
pub const ERROR_MARK: &str = "\u{25a0}";
pub const STATUS_MARK: &str = "\u{25e6}";
pub const SHELL_MARK: &str = "$";
pub const RUNNING_MARK: &str = "\u{00b7}";
pub const DONE_MARK: &str = "\u{2713}";
pub const FAILED_MARK: &str = "\u{2717}";
pub const LOAD_MORE_MARK: &str = "\u{2191}";
pub const LINE_MARK: &str = "\u{2442}";

pub const MARGIN_MARKS: &[&str] = &[USER_MARK, ASSISTANT_MARK, ERROR_MARK, STATUS_MARK];

pub fn display_width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

pub fn truncate_cells(text: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if display_width(text) <= max_width {
        return text.to_owned();
    }
    if max_width == 1 {
        return "…".to_owned();
    }
    let budget = max_width - 1;
    let mut out = String::new();
    let mut used = 0;
    for cluster in text.graphemes(true) {
        let cell = display_width(cluster);
        if used + cell > budget {
            break;
        }
        out.push_str(cluster);
        used += cell;
    }
    out.push('…');
    out
}

pub fn truncate_cells_start(text: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if display_width(text) <= max_width {
        return text.to_owned();
    }
    if max_width == 1 {
        return "…".to_owned();
    }
    let budget = max_width - 1;
    let mut kept: Vec<&str> = Vec::new();
    let mut used = 0;
    for cluster in text.graphemes(true).rev() {
        let cell = display_width(cluster);
        if used + cell > budget {
            break;
        }
        kept.push(cluster);
        used += cell;
    }
    let mut out = String::from("…");
    out.extend(kept.into_iter().rev());
    out
}

const TAB_STOP: usize = 4;

pub fn expand_tabs(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains('\t') {
        return text.into();
    }
    let mut out = String::with_capacity(text.len() + 8);
    let mut column = 0;
    for cluster in text.graphemes(true) {
        match cluster {
            "\t" => {
                let spaces = TAB_STOP - column % TAB_STOP;
                out.extend(std::iter::repeat_n(' ', spaces));
                column += spaces;
            }
            "\n" | "\r\n" | "\r" => {
                out.push_str(cluster);
                column = 0;
            }
            _ => {
                out.push_str(cluster);
                column += display_width(cluster);
            }
        }
    }
    out.into()
}

pub fn wrap_cells(text: &str, width: usize) -> Vec<String> {
    wrap_with_source(text, width)
        .into_iter()
        .map(|row| row.text)
        .collect()
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Wrapped {
    pub text: String,
    pub source: Vec<usize>,
}

impl Wrapped {
    pub fn covered(&self, spans: &[(usize, usize)]) -> Vec<bool> {
        self.source
            .iter()
            .map(|at| spans.iter().any(|(start, end)| start <= at && at < end))
            .collect()
    }
}
pub fn wrap_with_source(text: &str, width: usize) -> Vec<Wrapped> {
    if width == 0 {
        return vec![Wrapped::default()];
    }
    let mut expanded = String::with_capacity(text.len() + 8);
    let mut source = Vec::with_capacity(text.len() + 8);
    let mut column = 0;
    for (at, cluster) in text.grapheme_indices(true) {
        match cluster {
            "\t" => {
                let spaces = TAB_STOP - column % TAB_STOP;
                expanded.extend(std::iter::repeat_n(' ', spaces));
                source.extend(std::iter::repeat_n(at, spaces));
                column += spaces;
            }
            "\n" | "\r\n" | "\r" => {
                expanded.push('\n');
                source.push(at);
                column = 0;
            }
            _ => {
                for (offset, ch) in cluster.char_indices() {
                    expanded.push(ch);
                    source.push(at + offset);
                }
                column += display_width(cluster);
            }
        }
    }
    let mut rows = Vec::new();
    let mut row = Wrapped::default();
    let mut used = 0;
    let mut at = 0;
    for cluster in expanded.graphemes(true) {
        if cluster == "\n" {
            rows.push(std::mem::take(&mut row));
            used = 0;
            at += 1;
            continue;
        }
        let cell = display_width(cluster);
        if !row.text.is_empty() && used + cell > width {
            rows.push(std::mem::take(&mut row));
            used = 0;
        }
        for ch in cluster.chars() {
            row.text.push(ch);
            row.source.push(source[at]);
            at += 1;
        }
        used += cell;
    }
    rows.push(row);
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_cells_start_keeps_the_end() {
        assert_eq!(truncate_cells_start("abcdef", 10), "abcdef");
        assert_eq!(truncate_cells_start("abcdef", 4), "…def");
        assert_eq!(truncate_cells_start("中文混合text", 5), "…text");
        assert_eq!(truncate_cells_start("abc", 1), "…");
        assert_eq!(truncate_cells_start("abc", 0), "");
    }

    #[test]
    fn tabs_expand_to_the_next_stop_of_their_line() {
        assert_eq!(expand_tabs("\tx"), "    x");
        assert_eq!(expand_tabs("ab\tc\n\td"), "ab  c\n    d");
        assert_eq!(expand_tabs("中\tx"), "中  x");
        assert!(matches!(
            expand_tabs("plain"),
            std::borrow::Cow::Borrowed(_)
        ));
    }

    #[test]
    fn wrap_breaks_on_cells_not_chars() {
        assert_eq!(wrap_cells("中文中文", 4), vec!["中文", "中文"]);
        assert_eq!(wrap_cells("ab\n\ncd", 5), vec!["ab", "", "cd"]);
        assert_eq!(wrap_cells("中", 1), vec!["中"]);
        let family = "👨\u{200d}👩\u{200d}👧";
        assert_eq!(wrap_cells(&format!("a{family}"), 2), vec!["a", family]);
        for text in [
            "",
            "a",
            "中文中文",
            "👨\u{200d}👩\u{200d}👧x",
            "\ttab\tbed",
            "e\u{301}",
            "a\nb\n\n",
            "\u{200b}",
        ] {
            for width in 0..6 {
                let _ = wrap_cells(text, width);
                let _ = truncate_cells(text, width);
            }
            let _ = expand_tabs(text);
            let _ = display_width(text);
        }
    }

    fn wrap_cells_expanding_tabs_first(text: &str, width: usize) -> Vec<String> {
        if width == 0 {
            return vec![String::new()];
        }
        let normalized = expand_tabs(text).replace("\r\n", "\n").replace('\r', "\n");
        let mut rows = Vec::new();
        for line in normalized.split('\n') {
            if line.is_empty() {
                rows.push(String::new());
                continue;
            }
            let mut row = String::new();
            let mut row_width = 0;
            for cluster in line.graphemes(true) {
                let cell = display_width(cluster);
                if !row.is_empty() && row_width + cell > width {
                    rows.push(std::mem::take(&mut row));
                    row_width = 0;
                }
                row.push_str(cluster);
                row_width += cell;
            }
            rows.push(row);
        }
        rows
    }

    #[test]
    fn wrap_cells_splits_a_tabs_spaces_at_the_row_edge() {
        assert_eq!(wrap_cells("\tX", 2), vec!["  ", "  ", "X"]);
        assert_eq!(wrap_cells("abcde\tX", 6), vec!["abcde ", "  X"]);
        let corpus = [
            "",
            "a",
            "\tX",
            "\t",
            "ab\tX",
            "abc\tX",
            "abcd\tX",
            "abcde\tX",
            "中\tx",
            "\t\tX",
            "a\t\tb",
            "a\r\nb",
            "a\rb",
            "\ta\r\n\tb",
            "a\r\tb",
            "a\n\nb\n",
            "\n",
            "中文中文",
            "中文中",
            "a   b",
            "   ",
            "e\u{301}",
            "e\u{301}\tX",
            "\t/skill:commit now",
        ];
        for text in corpus {
            for width in 0..=12 {
                assert_eq!(
                    wrap_cells(text, width),
                    wrap_cells_expanding_tabs_first(text, width),
                    "{text:?} at width {width}"
                );
            }
        }
    }

    #[test]
    fn a_tabs_spaces_report_its_byte_on_the_next_row() {
        let drawn: Vec<(String, Vec<usize>)> = wrap_with_source("abcde\tX", 6)
            .into_iter()
            .map(|row| (row.text, row.source))
            .collect();
        assert_eq!(
            drawn,
            vec![
                ("abcde ".to_owned(), vec![0, 1, 2, 3, 4, 5]),
                ("  X".to_owned(), vec![5, 5, 6]),
            ],
            "one of the tab's three spaces stays on the first row"
        );
    }
}
