use unicode_width::UnicodeWidthChar;

#[derive(Debug)]
pub struct Emu {
    pub cols: usize,
    pub rows: usize,
    pub screen: Vec<Vec<char>>,
    pub styles: Vec<Vec<String>>,
    style: String,
    pub scrollback: Vec<String>,
    pub cx: usize,
    pub cy: usize,
    pub wrap_pending: bool,
    pub cursor_visible: bool,
    pub sync_depth: i32,
    pub sync_blocks: usize,
    pub visibility_changes: usize,
    pub bytes: usize,
    scroll_top: usize,
    scroll_bottom: usize,
    pub flickers: usize,
    had_text: Vec<bool>,
    blanked: Vec<bool>,
}

impl Emu {
    pub fn new(cols: usize, rows: usize) -> Self {
        Self {
            cols,
            rows,
            screen: vec![vec![' '; cols]; rows],
            styles: vec![vec![String::new(); cols]; rows],
            style: String::new(),
            scrollback: Vec::new(),
            cx: 0,
            cy: 0,
            wrap_pending: false,
            cursor_visible: true,
            sync_depth: 0,
            sync_blocks: 0,
            visibility_changes: 0,
            bytes: 0,
            scroll_top: 0,
            scroll_bottom: rows - 1,
            flickers: 0,
            had_text: vec![false; rows],
            blanked: vec![false; rows],
        }
    }

    pub fn row(&self, y: usize) -> String {
        self.screen[y]
            .iter()
            .collect::<String>()
            .trim_end()
            .to_owned()
    }

    pub fn rows_text(&self) -> Vec<String> {
        Vec::from_fn(self.rows, |y| self.row(y))
    }

    pub fn transcript(&self) -> Vec<String> {
        let mut all = self.scrollback.clone();
        all.extend(self.rows_text());
        while all.last().is_some_and(|l| l.is_empty()) {
            all.pop();
        }
        all
    }

    fn blank(&self, y: usize) -> bool {
        self.screen[y].iter().all(|&c| c == ' ')
    }

    fn note_blanked(&mut self, rows: impl IntoIterator<Item = usize>) {
        for y in rows {
            if self.had_text[y] && self.blank(y) {
                self.blanked[y] = true;
            }
        }
    }

    fn scroll_up(&mut self) {
        self.had_text.remove(self.scroll_top);
        self.had_text.insert(self.scroll_bottom, false);
        self.blanked.remove(self.scroll_top);
        self.blanked.insert(self.scroll_bottom, false);
        self.styles.remove(self.scroll_top);
        self.styles
            .insert(self.scroll_bottom, vec![self.style.clone(); self.cols]);
        let top = self.screen.remove(self.scroll_top);
        if self.scroll_top == 0 {
            self.scrollback
                .push(top.iter().collect::<String>().trim_end().to_owned());
        }
        self.screen.insert(self.scroll_bottom, vec![' '; self.cols]);
    }

    fn line_feed(&mut self) {
        if self.cy == self.scroll_bottom {
            self.scroll_up();
        } else {
            self.cy = (self.cy + 1).min(self.rows - 1);
        }
    }

    fn put(&mut self, c: char) {
        let width = c.width().unwrap_or(0);
        if width == 0 {
            return;
        }
        if self.wrap_pending {
            self.cx = 0;
            self.line_feed();
            self.wrap_pending = false;
        }
        if self.cx + width > self.cols {
            self.cx = 0;
            self.line_feed();
        }
        self.styles[self.cy][self.cx..self.cx + width].fill(self.style.clone());
        self.screen[self.cy][self.cx] = c;
        if width == 2 {
            self.screen[self.cy][self.cx + 1] = '\u{0}';
        }
        if self.cx + width >= self.cols {
            self.cx = self.cols - 1;
            self.wrap_pending = true;
        } else {
            self.cx += width;
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.had_text = Vec::from_fn(self.rows, |y| !self.blank(y));
        self.blanked = vec![false; self.rows];
        self.feed_bytes(bytes);
        self.flickers += (0..self.rows)
            .filter(|&y| self.blanked[y] && !self.blank(y))
            .count();
    }

    fn feed_bytes(&mut self, bytes: &[u8]) {
        self.bytes += bytes.len();
        let text = String::from_utf8_lossy(bytes).into_owned();
        let chars: Vec<char> = text.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            match chars[i] {
                '\x1b' => i = self.escape(&chars, i),
                '\r' => {
                    self.cx = 0;
                    self.wrap_pending = false;
                    i += 1;
                }
                '\n' => {
                    self.line_feed();
                    self.wrap_pending = false;
                    i += 1;
                }
                '\x08' => {
                    self.cx = self.cx.saturating_sub(1);
                    self.wrap_pending = false;
                    i += 1;
                }
                c if c.is_control() => i += 1,
                c => {
                    self.put(c);
                    i += 1;
                }
            }
        }
    }

    fn escape(&mut self, chars: &[char], start: usize) -> usize {
        match chars.get(start + 1) {
            Some('M') => {
                self.wrap_pending = false;
                if self.cy == self.scroll_top {
                    self.had_text.remove(self.scroll_bottom);
                    self.had_text.insert(self.scroll_top, false);
                    self.blanked.remove(self.scroll_bottom);
                    self.blanked.insert(self.scroll_top, false);
                    self.screen.remove(self.scroll_bottom);
                    self.screen.insert(self.scroll_top, vec![' '; self.cols]);
                    self.styles.remove(self.scroll_bottom);
                    self.styles
                        .insert(self.scroll_top, vec![self.style.clone(); self.cols]);
                } else {
                    self.cy = self.cy.saturating_sub(1);
                }
                start + 2
            }
            Some('[') => {
                let mut end = start + 2;
                while end < chars.len() && !('\u{40}'..='\u{7e}').contains(&chars[end]) {
                    end += 1;
                }
                if end >= chars.len() {
                    return chars.len();
                }
                let params: String = chars[start + 2..end].iter().collect();
                self.csi(&params, chars[end]);
                end + 1
            }
            Some(']') | Some('P') => {
                let mut end = start + 2;
                while end < chars.len() {
                    if chars[end] == '\x07' {
                        return end + 1;
                    }
                    if chars[end] == '\x1b' && chars.get(end + 1) == Some(&'\\') {
                        return end + 2;
                    }
                    end += 1;
                }
                chars.len()
            }
            _ => start + 2,
        }
    }

    fn csi(&mut self, params: &str, final_byte: char) {
        let private = params.starts_with('?');
        let nums: Vec<usize> = params
            .trim_start_matches('?')
            .split(';')
            .map(|p| p.parse().unwrap_or(0))
            .collect();
        let first = |default: usize| match nums.first() {
            Some(&n) if n > 0 => n,
            _ => default,
        };
        match (private, final_byte) {
            (false, 'H') | (false, 'f') => {
                let row = first(1);
                let col = nums.get(1).copied().filter(|n| *n > 0).unwrap_or(1);
                self.cy = (row - 1).min(self.rows - 1);
                self.cx = (col - 1).min(self.cols - 1);
                self.wrap_pending = false;
            }
            (false, 'A') => self.cy = self.cy.saturating_sub(first(1)),
            (false, 'B') => self.cy = (self.cy + first(1)).min(self.rows - 1),
            (false, 'C') => {
                self.cx = (self.cx + first(1)).min(self.cols - 1);
                self.wrap_pending = false;
            }
            (false, 'D') => {
                self.cx = self.cx.saturating_sub(first(1));
                self.wrap_pending = false;
            }
            (false, 'G') => {
                self.cx = (first(1) - 1).min(self.cols - 1);
                self.wrap_pending = false;
            }
            (false, 'r') => {
                self.scroll_top = first(1) - 1;
                self.scroll_bottom =
                    nums.get(1).copied().filter(|n| *n > 0).unwrap_or(self.rows) - 1;
                self.cx = 0;
                self.cy = 0;
                self.wrap_pending = false;
            }
            (false, 'm') => {
                if nums.first().is_none_or(|n| *n == 0) {
                    self.style.clear();
                }
                if !matches!(params, "" | "0") {
                    self.style.push_str(params);
                    self.style.push('m');
                }
            }
            (false, 'K') => {
                let (from, to) = match nums.first().copied().unwrap_or(0) {
                    1 => (0, self.cx + 1),
                    2 => (0, self.cols),
                    _ => (self.cx, self.cols),
                };
                self.styles[self.cy][from..to].fill(self.style.clone());
                for cell in &mut self.screen[self.cy][from..to] {
                    *cell = ' ';
                }
                self.note_blanked([self.cy]);
            }
            (false, 'J') => {
                let mode = nums.first().copied().unwrap_or(0);
                let rows: Vec<usize> = match mode {
                    3 => {
                        self.scrollback.clear();
                        Vec::new()
                    }
                    2 => (0..self.rows).collect(),
                    1 => (0..self.cy).collect(),
                    _ => (self.cy + 1..self.rows).collect(),
                };
                for &y in &rows {
                    self.styles[y].fill(self.style.clone());
                    self.screen[y] = vec![' '; self.cols];
                }
                if mode == 0 {
                    self.styles[self.cy][self.cx..].fill(self.style.clone());
                    for x in self.cx..self.cols {
                        self.screen[self.cy][x] = ' ';
                    }
                }
                self.note_blanked(rows.into_iter().chain([self.cy]));
            }
            (true, 'h') | (true, 'l') => {
                let on = final_byte == 'h';
                match nums.first().copied().unwrap_or(0) {
                    25 => {
                        if self.cursor_visible != on {
                            self.visibility_changes += 1;
                        }
                        self.cursor_visible = on;
                    }
                    2026 => {
                        if on {
                            self.sync_depth += 1;
                            self.sync_blocks += 1;
                        } else {
                            self.sync_depth -= 1;
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}
