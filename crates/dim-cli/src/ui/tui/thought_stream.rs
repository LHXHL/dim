use super::*;

pub(super) struct ModelLabel {
    pub(super) model: String,
    pub(super) effort: Option<String>,
}

impl ModelLabel {
    pub(super) fn new(configuration: &Configuration) -> Self {
        let mut model = format!("{} / {}", configuration.provider_id, configuration.model_id);
        if configuration.provider_id == crate::commands::login::LEGACY_CODEX_ID {
            model.push_str(" · ");
            model.push_str(t("Legacy"));
        }
        Self {
            model,
            effort: configuration
                .model_preferences
                .as_ref()
                .and_then(|preferences| preferences.reasoning_effort.clone()),
        }
    }

    pub(super) fn full(&self) -> String {
        match &self.effort {
            Some(effort) => format!("{} · {effort}", self.model),
            None => self.model.clone(),
        }
    }

    pub(super) fn fitted(&self, fits: impl Fn(&str) -> bool) -> Option<String> {
        let full = self.full();
        if fits(&full) {
            return Some(full);
        }
        if self.effort.is_some() && fits(&self.model) {
            return Some(self.model.clone());
        }
        None
    }
}

#[derive(Default)]
pub(super) struct ThoughtStream {
    pub(super) planner: StreamPlanner,
    pub(super) written: usize,
    pub(super) block: Option<usize>,
    pub(super) input: String,
    pub(super) base: usize,
    pub(super) sanitizer: crate::sanitize::Sanitizer,
    pub(super) raw_fed: usize,
    pub(super) seed: u64,
    pub(super) assembled: usize,
    pub(super) seen_revision: u64,
    pub(super) restart: bool,
}

impl ThoughtStream {
    pub(super) fn restart_input(&mut self) {
        self.input.clear();
        self.base = 0;
        self.sanitizer = crate::sanitize::Sanitizer::default();
        self.raw_fed = 0;
        self.planner.reset();
        self.restart = true;
    }
}

#[cfg(test)]
thread_local! {
    static THOUGHT_ASSEMBLY_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn take_thought_assembly_bytes() -> usize {
    THOUGHT_ASSEMBLY_BYTES.with(|cell| cell.replace(0))
}

pub(super) fn thought_fence_factory(
    markdown: MarkdownRenderer,
    palette: crate::ui::theme::Palette,
) -> Box<crate::ui::render::markdown::FenceFactory> {
    Box::new(move |opener: &str, width: usize| {
        let content = width
            .saturating_sub(crate::ui::text::gutter_width(width))
            .max(1);
        let machine = OpenFenceRows::new(&markdown, opener, content)?;
        Some(Box::new(ThoughtRows {
            inner: machine,
            width,
            palette: palette.clone(),
        }) as Box<dyn FenceMachine>)
    })
}

pub(super) struct ThoughtRows {
    pub(super) inner: OpenFenceRows,
    pub(super) width: usize,
    pub(super) palette: crate::ui::theme::Palette,
}

impl FenceMachine for ThoughtRows {
    fn feed_line(&mut self, line: &str) {
        self.inner.feed_line(line);
    }

    fn rewind(&mut self) {
        self.inner.rewind();
    }

    fn resized(&mut self, width: usize) {
        self.width = width;
        let content = width
            .saturating_sub(crate::ui::text::gutter_width(width))
            .max(1);
        self.inner.resized(content);
    }

    fn drain_committed(&mut self) -> (Vec<String>, usize) {
        let (rows, lines) = self.inner.drain_committed();
        (
            rows.iter()
                .map(|row| {
                    crate::ui::transcript::blocks::thinking_markdown_row(
                        row,
                        self.width,
                        &self.palette,
                    )
                })
                .collect(),
            lines,
        )
    }

    fn tail(&mut self, partial: &str) -> Vec<String> {
        let rows = self.inner.tail(partial);
        rows.iter()
            .map(|row| {
                crate::ui::transcript::blocks::thinking_markdown_row(row, self.width, &self.palette)
            })
            .collect()
    }

    fn finish(&mut self, remainder: &str) -> Vec<String> {
        let rows = self.inner.finish(remainder);
        rows.iter()
            .map(|row| {
                crate::ui::transcript::blocks::thinking_markdown_row(row, self.width, &self.palette)
            })
            .collect()
    }
}

pub(super) struct ThoughtFrame {
    pub(super) written: usize,
    pub(super) commit: String,
    pub(super) source: Block,
    pub(super) tail: Vec<String>,
    pub(super) committed_end: Option<usize>,
}

pub(super) const THINKING_REVEAL_DELAY: Duration = Duration::from_millis(250);

pub(super) struct DisplayedExcerpt {
    pub(super) text: String,
    pub(super) next: String,
    pub(super) at: Instant,
    pub(super) first_seen: Instant,
    pub(super) revealed: bool,
}

#[derive(Debug, Default)]
pub(super) struct PendingSwitches {
    pub(super) resumes: usize,
    pub(super) forks: usize,
    pub(super) new_sessions: usize,
    pub(super) deletes: Vec<String>,
}

impl PendingSwitches {
    pub(super) fn begin(&mut self, kind: SwitchKind) {
        match kind {
            SwitchKind::Resumed => self.resumes += 1,
            SwitchKind::Forked => self.forks += 1,
            SwitchKind::New => self.new_sessions += 1,
        }
    }

    pub(super) fn end(&mut self, kind: SwitchKind) {
        match kind {
            SwitchKind::Resumed => self.resumes = self.resumes.saturating_sub(1),
            SwitchKind::Forked => self.forks = self.forks.saturating_sub(1),
            SwitchKind::New => self.new_sessions = self.new_sessions.saturating_sub(1),
        }
    }

    pub(super) fn begin_delete(&mut self, session_id: &str) {
        self.deletes.push(session_id.to_owned());
    }

    pub(super) fn end_delete(&mut self, session_id: &str) {
        if let Some(index) = self.deletes.iter().position(|id| id == session_id) {
            self.deletes.remove(index);
        }
    }

    pub(super) fn any(&self) -> bool {
        self.resumes > 0 || self.forks > 0 || self.new_sessions > 0 || !self.deletes.is_empty()
    }

    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }
}

impl App {
    pub(super) fn assemble_thought_source(
        &mut self,
        id: &str,
        source: &Block,
        committed_end: Option<usize>,
    ) -> bool {
        let restart = self.thoughts.get(id).is_some_and(|stream| stream.restart);
        if let Some(stream) = self.thoughts.get_mut(id) {
            stream.restart = false;
        }
        if let Some(end) = committed_end {
            let index = self
                .thoughts
                .get(id)
                .and_then(|stream| stream.block)
                .and_then(|block| block.checked_sub(self.dropped));
            let text_len = index.and_then(|index| match self.history.get(index) {
                Some(Block::Thinking { text, .. }) => Some(text.len()),
                _ => None,
            });
            let keep = match (index, self.thoughts.get(id)) {
                (Some(index), Some(stream)) if !restart && end < text_len.unwrap_or(0) => {
                    let limit = end.min(text_len.unwrap_or(0));
                    stream.base <= limit
                        && matches!(
                            self.history.get(index),
                            Some(Block::Thinking { text, .. })
                                if text.as_bytes().get(stream.base..limit)
                                    == stream.input.as_bytes().get(..limit - stream.base)
                        )
                }
                _ => false,
            };
            let (delta, fresh) = {
                let stream = self.thoughts.entry(id.to_owned()).or_default();
                let start = if restart {
                    0
                } else {
                    stream
                        .assembled
                        .max(text_len.unwrap_or(0))
                        .saturating_sub(stream.base)
                };
                let stop = end.saturating_sub(stream.base);
                let delta = stream.input.get(start..stop).unwrap_or("").to_owned();

                #[cfg(test)]
                THOUGHT_ASSEMBLY_BYTES.with(|cell| cell.set(cell.get() + delta.len()));
                (delta, restart)
            };
            match index {
                Some(index) => {
                    if let (
                        Block::Thinking {
                            source_id,
                            text,
                            excerpt,
                            elapsed_ms,
                            expanded,
                            ..
                        },
                        Block::Thinking {
                            source_id: sid,
                            excerpt: e,
                            elapsed_ms: ms,
                            expanded: ex,
                            ..
                        },
                    ) = (&mut self.history[index], source)
                    {
                        if fresh {
                            text.clear();
                        }
                        if end < text.len() && !keep {
                            text.truncate(end);
                        }
                        text.push_str(&delta);
                        *source_id = sid.clone();
                        *excerpt = e.clone();
                        *elapsed_ms = *ms;
                        *expanded = *ex;
                    }
                    if let Some(stream) = self.thoughts.get_mut(id) {
                        stream.assembled = end;
                    }
                    false
                }
                None => {
                    let mut block = source.clone();
                    if let Block::Thinking { text, .. } = &mut block {
                        *text = delta;
                    }
                    self.record(block);
                    let stream = self.thoughts.entry(id.to_owned()).or_default();
                    stream.block = Some(self.dropped + self.history.len() - 1);
                    stream.assembled = end;
                    true
                }
            }
        } else {
            let index = self
                .thoughts
                .get(id)
                .and_then(|stream| stream.block)
                .and_then(|block| block.checked_sub(self.dropped));
            match index {
                Some(index) => {
                    let keep = match (&self.history[index], source) {
                        (
                            Block::Thinking { text: old_text, .. },
                            Block::Thinking { text: new_text, .. },
                        ) => {
                            new_text.len() < old_text.len()
                                && old_text.starts_with(new_text.as_str())
                        }
                        _ => false,
                    };
                    if keep {
                        if let (
                            Block::Thinking {
                                source_id,
                                excerpt,
                                elapsed_ms,
                                expanded,
                                ..
                            },
                            Block::Thinking {
                                source_id: sid,
                                excerpt: e,
                                elapsed_ms: ms,
                                expanded: ex,
                                ..
                            },
                        ) = (&mut self.history[index], source)
                        {
                            *source_id = sid.clone();
                            *excerpt = e.clone();
                            *elapsed_ms = *ms;
                            *expanded = *ex;
                        }
                    } else {
                        self.history[index] = source.clone();
                    }
                    false
                }
                None => {
                    self.record(source.clone());
                    let stream = self.thoughts.entry(id.to_owned()).or_default();
                    stream.block = Some(self.dropped + self.history.len() - 1);
                    true
                }
            }
        }
    }

    pub(super) fn rewrite_stream_block(&mut self, source: Block) {
        let index = self
            .stream_block
            .and_then(|id| id.checked_sub(self.dropped));
        match index.and_then(|index| self.history.get_mut(index)) {
            Some(block) => {
                *block = source;
                self.mark_rewritten(self.stream_block.unwrap_or(0));
            }
            None => self.record(source),
        }
    }
}
