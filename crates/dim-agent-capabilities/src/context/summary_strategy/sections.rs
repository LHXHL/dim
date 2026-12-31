use super::*;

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
        let mut fence = None;
        let mut list = None;
        for line in text.lines() {
            let trimmed = line.trim_start();
            let fenced = fence.is_some();
            let code = in_code(&mut fence, line);
            if !code && let Some(index) = heading(trimmed) {
                body = &mut sections.bodies[index];
                list = LISTS.iter().find(|(i, ..)| *i == index);
                continue;
            }
            if let Some(&(_, prefix, ..)) = list {
                if fenced != fence.is_some() || trimmed.is_empty() {
                    continue;
                }
                let bullet = BULLETS.iter().any(|p| trimmed.starts_with(p))
                    || item(trimmed, prefix).0.is_some();
                if code && (fenced || !bullet) {
                    if !body.is_empty() {
                        body.pop();
                        body.push_str(" | ");
                    } else if bullet || empty_marker(trimmed.trim_end()) {
                        body.push_str(&format!("`{}`", trimmed.trim_end()));
                        body.push('\n');
                        continue;
                    }
                }
                body.push_str(trimmed.trim_end());
            } else {
                body.push_str(line);
            }
            body.push('\n');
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
                parts.push(format!("## {title}\n{}", self.bodies[index].trim()));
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

fn in_code(fence: &mut Option<(u8, usize)>, line: &str) -> bool {
    let trimmed = line.trim_start();
    let marker = trimmed.as_bytes().first().copied();
    let width = trimmed.bytes().take_while(|&b| Some(b) == marker).count();
    if let Some((kind, size)) = *fence {
        if marker == Some(kind) && width >= size && trimmed[width..].trim().is_empty() {
            *fence = None;
        }
    } else if let Some(kind @ (b'`' | b'~')) = marker
        && width >= 3
    {
        *fence = Some((kind, width));
    } else {
        return line.len() - trimmed.len() >= 4;
    }
    true
}

const LISTS: [(usize, char, usize, f64); 3] =
    [(2, 'R', 16, 0.40), (3, 'P', 24, 0.25), (4, 'F', 12, 0.35)];

const BULLETS: [&str; 3] = ["- ", "* ", "+ "];

fn item(line: &str, prefix: char) -> (Option<u32>, &str) {
    let line = line.trim();
    let line = BULLETS
        .iter()
        .find_map(|p| line.strip_prefix(p))
        .unwrap_or(line)
        .trim();
    if let Some((id, body)) = line.strip_prefix('[').and_then(|s| s.split_once(']'))
        && let Some(number) = id.strip_prefix([prefix, prefix.to_ascii_lowercase()])
        && let Ok(number @ 1..=999_999) = number.parse()
    {
        (Some(number), body.trim())
    } else {
        (None, line)
    }
}

fn clipped(text: &str, cap: usize) -> String {
    if text.len() <= cap {
        return text.to_owned();
    }
    let half = (cap - 3) / 2;
    format!(
        "{}…{}",
        &text[..text.floor_char_boundary(half)],
        &text[text.ceil_char_boundary(text.len() - half)..]
    )
}

impl Sections {
    pub(super) fn carry(&mut self, previous: &Self, budget: f64) {
        let allowance = (budget * 0.03).min(4096.) * 4.;
        for (index, prefix, limit, share) in LISTS {
            let body = &mut self.bodies[index];
            let mut entries = std::collections::BTreeMap::<u32, (bool, String)>::new();
            let mut dropped = false;
            let mut ids = std::collections::HashMap::new();
            let mut next = 0;
            for (current, source) in [
                (false, previous.bodies[index].as_str()),
                (true, body.as_str()),
            ] {
                let mut lines = source
                    .lines()
                    .map(|line| item(line, prefix))
                    .filter(|(_, text)| !text.is_empty() && !empty_marker(text))
                    .collect::<Vec<_>>();
                let reserved: std::collections::BTreeSet<_> =
                    lines.iter().filter_map(|(id, _)| *id).collect();
                lines.retain(|(id, text)| {
                    let (marker, reason) =
                        text.split_once(char::is_whitespace).unwrap_or((text, ""));
                    if let Some(id) = id
                        && marker.eq_ignore_ascii_case("[DROPPED]")
                    {
                        let id = ids
                            .get(&clipped(reason.trim(), 500))
                            .copied()
                            .unwrap_or(*id);
                        if let Some((_, old)) = entries.remove(&id) {
                            ids.remove(&old);
                        }
                        dropped = true;
                        return false;
                    }
                    true
                });
                let lines: Vec<_> = lines
                    .into_iter()
                    .map(|(id, text)| (id, clipped(text, 500)))
                    .collect();
                let mut stable = false;
                for (id, text) in &lines {
                    if let (Some(id), Some(old)) = (id, ids.get(text)) {
                        stable = id == old;
                        if !stable {
                            break;
                        }
                    }
                }
                for (id, text) in lines {
                    let reusable = id.filter(|id| {
                        entries
                            .get(id)
                            .is_none_or(|(written, _)| !written && prefix != 'P' && stable)
                    });
                    let id = ids.get(&text).copied().or(reusable).unwrap_or_else(|| {
                        next += 1;
                        while reserved.contains(&next) || entries.contains_key(&next) {
                            next += 1;
                        }
                        next
                    });
                    if let Some((_, old)) = entries.insert(id, (current, text.clone())) {
                        ids.remove(&old);
                    }
                    ids.insert(text, id);
                }
                next = next.max(reserved.last().copied().unwrap_or_default());
            }
            let mut ranked: Vec<_> = entries.into_iter().collect();
            ranked.sort_by_key(|(id, (current, _))| (*current, *id));
            let mut room = (allowance * share) as usize;
            let mut kept = Vec::new();
            for (id, (_, text)) in ranked.into_iter().rev() {
                let label = format!("- [{prefix}{id}] ");
                let cap = room.saturating_sub(label.len() + 1).min(500);
                if cap < text.len().min(48) {
                    continue;
                }
                let line = format!("{label}{}", clipped(&text, cap));
                room -= line.len() + 1;
                kept.push((id, line));
                if kept.len() == limit {
                    break;
                }
            }
            if !kept.is_empty() {
                kept.sort_by_key(|(id, _)| *id);
                *body = kept
                    .into_iter()
                    .map(|(_, line)| line)
                    .collect::<Vec<_>>()
                    .join("\n");
            } else if dropped || !body.trim().is_empty() {
                *body = "None.".into();
            }
        }
    }
}
