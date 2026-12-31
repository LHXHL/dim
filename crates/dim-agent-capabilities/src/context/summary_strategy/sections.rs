use super::*;
use std::collections::HashSet;

pub(super) const TITLES: [&str; 6] = [
    "Current Task",
    "Next Step",
    "User Rules",
    "Key Paths",
    "Ruled-Out Approaches",
    "Completed Work",
];

#[derive(Clone, Default)]
pub(super) struct Sections {
    bodies: [String; TITLES.len()],
    extra: String,
}

fn heading(line: &str) -> Option<usize> {
    let title = line.trim_start_matches('#');
    if !(1..=3).contains(&(line.len() - title.len())) {
        return None;
    }
    let title = title.trim().trim_end_matches(':').trim_end();
    let numbered = title.trim_start_matches(|c: char| c.is_ascii_digit());
    let title = if numbered.len() < title.len() {
        numbered.strip_prefix(['.', ')'])?.trim_start()
    } else {
        title
    };
    TITLES.iter().position(|s| title.eq_ignore_ascii_case(s))
}

impl Sections {
    pub(super) fn parse(text: &str) -> Self {
        let mut sections = Self::default();
        let mut body = &mut sections.extra;
        let mut layout = Layout::default();
        let mut prefix = None;
        for line in text.lines() {
            if let Line::Heading(index) = layout.scan(line, prefix) {
                body = &mut sections.bodies[index];
                prefix = LISTS.iter().find(|l| l.0 == index).map(|l| l.1);
            } else {
                body.push_str(line);
                body.push('\n');
            }
        }
        if let Some((marker, width)) = layout.fence {
            body.push_str(&char::from(marker).to_string().repeat(width));
        }
        sections
    }

    fn absent(&self, index: usize) -> bool {
        let body = self.bodies[index].trim();
        body.is_empty() || (index < 2 && empty_marker(body))
    }

    pub(super) fn is_empty(&self) -> bool {
        self.extra.trim().is_empty() && self.bodies.iter().all(|body| body.trim().is_empty())
    }

    pub(super) fn missing(&self) -> Vec<&'static str> {
        TITLES
            .into_iter()
            .enumerate()
            .filter_map(|(i, name)| self.absent(i).then_some(name))
            .collect()
    }

    pub(super) fn fill(&mut self, mut repair: Self) {
        for index in 0..TITLES.len() {
            if self.absent(index) && !repair.absent(index) {
                self.bodies[index] = std::mem::take(&mut repair.bodies[index]);
            }
        }
    }

    pub(super) fn fill_known(&mut self, input: &CompactionInput, cut: usize) {
        if !self.absent(3) {
            return;
        }
        let mut paths = Vec::new();
        let mut record = |path: &'_ str| {
            if paths.len() < 24
                && !path.is_empty()
                && !path.contains(['\n', '\r'])
                && path.len() <= 500
                && !paths.iter().any(|old| old == path)
            {
                paths.push(path.to_owned());
            }
        };
        for (entry, effect) in input.tool_effects.iter().rev() {
            if *entry <= cut
                && let ToolEffect::FileWritten { path } = effect
            {
                record(path);
            }
        }
        for entry in input.history[..cut].iter().rev() {
            let MessageContent::Parts(parts) = &entry.message.content else {
                continue;
            };
            for part in parts.iter().rev() {
                if let MessagePart::ToolUse { name, input, .. } = part
                    && matches!(name.as_str(), "read" | "write" | "edit")
                    && let Some(path) = input.get("path").and_then(serde_json::Value::as_str)
                {
                    record(path);
                }
            }
        }
        for path in paths.into_iter().rev() {
            if path.starts_with('[') {
                self.bodies[3].push_str(&format!("- `{path}`\n"));
            } else {
                self.bodies[3].push_str(&format!("- {path}\n"));
            }
        }
    }

    pub(super) fn render(&self) -> String {
        let mut parts = Vec::new();
        for (index, title) in TITLES.iter().enumerate() {
            if !self.absent(index) {
                parts.push(format!("## {title}\n{}", self.bodies[index].trim_end()));
            }
        }
        if !self.extra.trim().is_empty() {
            parts.push(self.extra.trim().to_owned());
        }
        parts.join("\n\n")
    }
}

fn empty_marker(body: &str) -> bool {
    ["None", "N/A", "无"].iter().any(|none| {
        body.trim_end_matches(['.', '。'])
            .eq_ignore_ascii_case(none)
    })
}

fn column(line: &str, suffix: &str) -> usize {
    line[..line.len() - suffix.len()].chars().fold(0, |col, c| {
        if c == '\t' {
            col + 4 - col % 4
        } else {
            col + 1
        }
    })
}

fn in_fence(fence: &mut Option<(u8, usize)>, trimmed: &str) -> bool {
    let marker = trimmed.as_bytes().first().copied();
    let width = trimmed.bytes().take_while(|&b| Some(b) == marker).count();
    if let Some((kind, size)) = *fence {
        if marker == Some(kind) && width >= size && trimmed[width..].trim().is_empty() {
            *fence = None;
        }
    } else if let Some(kind @ (b'`' | b'~')) = marker
        && width >= 3
        && (kind != b'`' || !trimmed[width..].contains(char::from(kind)))
    {
        *fence = Some((kind, width));
    } else {
        return false;
    }
    true
}

const LISTS: [(usize, char, usize, f64); 3] =
    [(2, 'R', 16, 0.40), (3, 'P', 24, 0.25), (4, 'F', 12, 0.35)];

fn withdrawal(text: &str) -> Option<&str> {
    let (word, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    word.eq_ignore_ascii_case("[DROPPED]")
        .then(|| rest.trim_start())
}

struct Item {
    id: Option<u64>,
    text: String,
    dropped: bool,
}

#[derive(Default)]
struct Layout {
    fence: Option<(u8, usize)>,
    item: Option<(usize, usize)>,
}

enum Line<'a> {
    Heading(usize),
    Start { id: Option<u64>, text: &'a str },
    Code,
    Continuation,
}

impl Layout {
    fn scan<'a>(&mut self, line: &'a str, prefix: Option<char>) -> Line<'a> {
        let left = line.trim_start();
        let indent = column(line, left);
        if indent >= 4 || in_fence(&mut self.fence, left) {
            return Line::Code;
        }
        if self.item.is_none_or(|(_, body)| indent < body)
            && let Some(index) = heading(left)
        {
            self.item = None;
            return Line::Heading(index);
        }
        if self.item.is_some_and(|(start, _)| indent > start) {
            return Line::Continuation;
        }
        let number = left.trim_start_matches(|c: char| c.is_ascii_digit());
        let bullet = if number.len() < left.len() {
            number.strip_prefix(['.', ')'])
        } else {
            left.strip_prefix(['-', '*', '+'])
        }
        .filter(|tail| tail.starts_with(char::is_whitespace));
        let mut text = bullet.unwrap_or(left).trim_start();
        let mut body = column(line, text);
        if let Some(tail) = bullet {
            let marker_end = column(line, tail);
            if body > marker_end + 4 {
                body = marker_end + 1;
                text = tail;
            }
        }
        let mut id = None;
        if let Some(prefix) = prefix
            && let Some((label, rest)) = text.strip_prefix('[').and_then(|s| s.split_once(']'))
            && (rest.is_empty() || rest.starts_with(char::is_whitespace))
            && let Some(digits) = label.strip_prefix([prefix, prefix.to_ascii_lowercase()])
            && let Ok(n @ 1..) = digits.parse::<u32>()
        {
            id = Some(u64::from(n));
            text = rest.trim_start();
            if bullet.is_none() {
                body = column(line, text);
            }
        } else if bullet.is_none() {
            if prefix.is_some() && !left.is_empty() && !empty_marker(left.trim_end()) {
                self.item.get_or_insert((indent, indent + 1));
            }
            return Line::Continuation;
        }
        self.item = Some((indent, body));
        in_fence(&mut self.fence, text);
        Line::Start { id, text }
    }
}

fn items(body: &str, prefix: char) -> Vec<Item> {
    let mut result = Vec::<Item>::new();
    let mut layout = Layout::default();
    for line in body.lines() {
        let kind = layout.scan(line, Some(prefix));
        let (id, text, notice) = match kind {
            Line::Start { id, text } => (id, text, withdrawal(text)),
            _ if result.is_empty() && line.trim().is_empty() => continue,
            _ => (None, line, None),
        };
        if result.is_empty() || matches!(kind, Line::Start { .. }) {
            result.push(Item {
                id,
                text: String::new(),
                dropped: notice.is_some(),
            });
        }
        let entry = result.last_mut().unwrap();
        if !entry.text.is_empty() {
            entry.text.push('\n');
        }
        entry.text.push_str(notice.unwrap_or(text));
    }
    result.retain_mut(|item| {
        item.text.truncate(item.text.trim_end().len());
        item.dropped || (!item.text.is_empty() && !empty_marker(item.text.trim_start()))
    });
    result
}

impl Sections {
    pub(super) fn carry(&mut self, previous: &Self, budget: f64) {
        let allowance = (budget * 0.03).min(4096.) * 4.;
        for (index, prefix, limit, share) in LISTS {
            let body = &mut self.bodies[index];
            let mut old = items(&previous.bodies[index], prefix);
            let draft = items(body, prefix);
            let mut used = HashSet::new();
            let taken: HashSet<_> = old.iter().filter_map(|i| i.id).collect();
            let mut free = (1..).filter(|n| !taken.contains(n));
            for item in &mut old {
                if !item.id.is_some_and(|id| used.insert(id)) {
                    item.id = free.next();
                }
            }
            used.clear();
            let reserved: HashSet<_> = draft.iter().filter_map(|i| i.id).collect();
            let notices = draft.iter().filter(|item| item.dropped);
            let withdrawn: HashSet<_> = notices.filter_map(|item| item.id).collect();
            let ids = old.iter().chain(&draft).filter_map(|item| item.id);
            let mut next = ids.max().unwrap_or_default();
            let trusted = draft.iter().all(|new| {
                new.id.is_none() || !old.iter().any(|o| o.text == new.text && o.id != new.id)
            });
            let mut output = String::new();
            let mut seen = HashSet::new();
            for (i, item) in draft.iter().chain(&old).enumerate() {
                let current = i < draft.len();
                if item.dropped {
                    continue;
                }
                if !current
                    && (used.len() >= limit
                        || !seen.insert(&item.text)
                        || draft.iter().any(|new| {
                            new.text == item.text || (trusted && new.dropped && new.id == item.id)
                        }))
                {
                    continue;
                }
                let mut matches = old
                    .iter()
                    .filter(|o| o.text == item.text)
                    .filter_map(|o| o.id);
                let id = if let Some(id) = item.id
                    && current
                    && !withdrawn.contains(&id)
                    && !used.contains(&id)
                {
                    id
                } else if let Some(id) =
                    matches.find(|n| !used.contains(n) && !reserved.contains(n))
                {
                    id
                } else {
                    next += 1;
                    next
                };
                let text = &item.text;
                let sep = if text.starts_with(char::is_whitespace)
                    || withdrawal(text).is_some()
                    || in_fence(&mut None, text.lines().next().unwrap())
                {
                    "\n"
                } else {
                    " "
                };
                let line = format!("- [{prefix}{id}]{sep}{text}\n");
                if current || output.len() + line.len() <= (allowance * share) as usize {
                    output.push_str(&line);
                    used.insert(id);
                }
            }
            if output.is_empty() && !body.trim().is_empty() {
                output.push_str("None.");
            }
            *body = output;
        }
    }
}

#[cfg(test)]
mod tests;
