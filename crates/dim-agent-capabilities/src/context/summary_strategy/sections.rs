use super::*;

pub(super) const TITLES: [&str; 6] = [
    "Current Task",
    "Next Step",
    "User Rules",
    "Key Paths",
    "Ruled-Out Approaches",
    "Completed Work",
];

#[derive(Default)]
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
        for line in text.lines() {
            let trimmed = line.trim_start();
            let marker = trimmed.as_bytes().first().copied();
            let width = trimmed.bytes().take_while(|&b| Some(b) == marker).count();
            if let Some((kind, size)) = fence {
                if marker == Some(kind) && width >= size && trimmed[width..].trim().is_empty() {
                    fence = None;
                }
            } else if let Some(kind @ (b'`' | b'~')) = marker
                && width >= 3
            {
                fence = Some((kind, width));
            } else if line.len() - trimmed.len() < 4
                && let Some(index) = heading(trimmed)
            {
                body = &mut sections.bodies[index];
                continue;
            }
            body.push_str(line);
            body.push('\n');
        }
        sections
    }

    fn absent(&self, index: usize) -> bool {
        let body = self.bodies[index].trim();
        body.is_empty()
            || (index < 2
                && ["None", "N/A", "无"].iter().any(|none| {
                    body.trim_end_matches(['.', '。'])
                        .eq_ignore_ascii_case(none)
                }))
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
        let mut paths = Vec::new();
        let mut failed = false;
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
            if *entry > cut {
                continue;
            }
            match effect {
                ToolEffect::FileWritten { path } => record(path),
                ToolEffect::CommandRun {
                    exit_code, signal, ..
                } => {
                    failed |= signal.is_some() || exit_code.is_some_and(|code| code != 0);
                }
            }
        }
        for entry in input.history[..cut].iter().rev() {
            let MessageContent::Parts(parts) = &entry.message.content else {
                continue;
            };
            for part in parts.iter().rev() {
                match part {
                    MessagePart::ToolUse { name, input, .. }
                        if matches!(name.as_str(), "read" | "write" | "edit") =>
                    {
                        if let Some(path) = input.get("path").and_then(serde_json::Value::as_str) {
                            record(path);
                        }
                    }
                    MessagePart::ToolResult {
                        is_error: Some(true),
                        ..
                    } => failed = true,
                    _ => {}
                }
            }
        }
        if self.absent(3) {
            for path in paths.into_iter().rev() {
                self.bodies[3].push_str(&format!("- {path}\n"));
            }
            if self.absent(3) {
                self.bodies[3] = "None.".into();
            }
        }
        if self.absent(4) && !failed {
            self.bodies[4] = "None.".into();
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
