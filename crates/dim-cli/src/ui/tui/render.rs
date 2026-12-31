use super::*;

pub(super) struct ToolHit<'a> {
    pub group: &'a ToolGroup,
    pub offsets: std::borrow::Cow<'a, ToolOffsets>,
    pub start: usize,
    pub row: usize,
}

impl App {
    pub(super) fn revealing(&self) -> bool {
        self.snapshot.as_ref().is_some_and(|s| {
            s.rows
                .iter()
                .any(|row| self.revealing_row(row) && self.shown(&row.row_id) < row.text.len())
        })
    }

    pub(super) fn shown(&self, row_id: &str) -> usize {
        self.revealed.get(row_id).map_or(0, |(_, shown)| *shown)
    }

    pub(super) fn revealing_row(&self, row: &ViewRow) -> bool {
        row.kind == RowKind::StreamingAssistant
            || (row.kind == RowKind::AssistantMessage && self.revealed.contains_key(&row.row_id))
    }

    pub(super) fn advance_reveal(&mut self) {
        let Some(snapshot) = &self.snapshot else {
            self.revealed.clear();
            return;
        };
        let now = Instant::now();
        let mut next = std::collections::HashMap::new();
        for row in &snapshot.rows {
            if !self.revealing_row(row) {
                continue;
            }
            let text = row.text.as_str();
            let (mut pace, _) = self
                .revealed
                .remove(&row.row_id)
                .unwrap_or_else(|| (Reveal::new(now), 0));
            let ended = row.kind == RowKind::AssistantMessage;
            let mut end = pace.advance(now, text.len(), ended).min(text.len());
            while !text.is_char_boundary(end) {
                end += 1;
            }
            next.insert(row.row_id.clone(), (pace, end));
        }
        self.revealed = next;
    }

    pub(super) fn frame(&mut self, size: (u16, u16)) -> Frame {
        self.advance_reveal();
        self.refresh_excerpts(Instant::now());
        let cols = size.0 as usize;
        let width = cols.saturating_sub(2 + MARGIN).max(1);
        let mut frame = Frame::default();
        let fullscreen_home_visible =
            self.fullscreen && self.session_id.is_empty() && self.failure.is_none();
        if !self.banner_committed && !fullscreen_home_visible {
            let text = banner(
                cols,
                &self.palette,
                &self.workspace,
                self.branch.as_deref().unwrap_or(t("Not available")),
                &self.banner_version(),
            );
            self.record(Block::Banner);
            frame.commits.push(text);
            self.banner_committed = true;
        }
        let ready = self.arm_window();
        if ready && let Some(shown) = self.pending_line.take() {
            let lines = self.snapshot.as_ref().map_or(&[][..], |s| &s.lines[..]);
            let label = match line_name(lines, &shown) {
                name if shown == ROOT_BRANCH_ID || name == short_id(&shown) => format!("⑂ {name}"),
                name => format!("⑂ {name} · {}", short_id(&shown)),
            };
            let row = boundary_line(&label, width);
            let text = chunk(&[fg(&row, &self.palette.muted)]);
            self.record(Block::Boundary(label));
            frame.commits.push(text);
        }
        if ready && std::mem::take(&mut self.load_more) {
            let hidden = self.hidden_messages();
            if hidden > 0
                || self
                    .snapshot
                    .as_ref()
                    .is_some_and(|s| s.earlier != Earlier::AtStart)
            {
                let block = Block::LoadMore(hidden);
                let text = chunk(&render_block(
                    &block,
                    width,
                    &self.palette,
                    &self.markdown,
                    self.fullscreen,
                ));
                self.record(block);
                frame.commits.push(text);
            }
        }
        self.refresh_messages();
        let (commits, sources, tail) = self.transcript(width);
        for (text, (source, placement)) in commits.into_iter().zip(sources) {
            if let Block::ToolGroup(group) = &source
                && !group.cards.is_empty()
                && self.fullscreen
            {
                self.card_blocks.push(self.dropped + self.history.len());
            }
            if let Block::User { pending: true, .. } = &source
                && self.fullscreen
            {
                self.message_blocks.push(self.dropped + self.history.len());
            }
            match placement {
                Placement::New => self.record(source),
                Placement::Stream => {
                    self.record(source);
                    self.stream_block = Some(self.dropped + self.history.len() - 1);
                }
                Placement::Continue => self.rewrite_stream_block(source),
                Placement::Thought {
                    id,
                    finished,
                    written,
                    committed_end,
                } => {
                    if let Some(stream) = self.thoughts.get_mut(&id) {
                        stream.written = written;
                    }
                    self.assemble_thought_source(&id, &source, committed_end);
                    if finished {
                        self.thoughts.remove(&id);
                    }
                }
            }
            if !text.is_empty() {
                frame.commits.push(text);
            }
        }
        if !self.awaiting_window
            && let Some(kind) = self.pending_boundary.take()
        {
            let label = match kind {
                SwitchKind::New => t("new session").to_owned(),
                SwitchKind::Forked => {
                    let sid = self.session_id.get(..8).unwrap_or(&self.session_id);
                    tf(
                        "forked {id} · {count} messages",
                        &[("id", sid), ("count", &self.window_messages.to_string())],
                    )
                }
                SwitchKind::Resumed => {
                    let sid = self.session_id.get(..8).unwrap_or(&self.session_id);
                    tf(
                        "resumed {id} · {count} messages",
                        &[("id", sid), ("count", &self.window_messages.to_string())],
                    )
                }
            };
            let line = boundary_line(&label, width);
            let text = chunk(&[fg(&line, &self.palette.muted)]);
            self.record(Block::Boundary(label));
            frame.commits.push(text);
        }
        if ready && let Some(landing) = self.landing.take() {
            let block = self.snapshot.as_ref().and_then(|snapshot| {
                let row = snapshot
                    .rows
                    .iter()
                    .find(|row| row.row_id == landing.row_id)?;
                self.block_of(row)
            });
            if let Some(id) = block {
                self.jump = Some(if landing.pick {
                    Jump::Block(id)
                } else {
                    Jump::Before(id)
                });
            }
        }
        for notice in std::mem::take(&mut self.notices) {
            let rows = gutter_text(STATUS_MARK, &notice, width, &self.palette.muted);
            let text = chunk(&rows);
            let tone = Tone::Muted;
            self.record(Block::Status { text: notice, tone });
            frame.commits.push(text);
        }
        for block in std::mem::take(&mut self.reports) {
            let text = chunk(&render_block(
                &block,
                width,
                &self.palette,
                &self.markdown,
                self.fullscreen,
            ));
            let id = self.dropped + self.history.len();
            self.record(block);
            frame.commits.push(text);
            if self.fullscreen && self.jump.is_none() {
                self.jump = Some(Jump::ShowTall(id));
            }
        }
        for run in std::mem::take(&mut self.shell_runs) {
            let block = Block::Shell(run);
            let text = chunk(&render_block(
                &block,
                width,
                &self.palette,
                &self.markdown,
                self.fullscreen,
            ));
            self.record(block);
            frame.commits.push(text);
        }
        if let Some(message) = self.failure.clone()
            && !self.failure_committed
        {
            self.failure_committed = true;
            let text = pad_block(&[
                String::new(),
                tf("Error: {message}", &[("message", &message)]),
            ]);
            self.record(Block::Failure(message));
            frame.commits.push(text);
            let status = if self.failure_resumable {
                let invocation = self.retry_invocation();
                let resume = match self.resume_target() {
                    Some(session) => format!("{invocation} --resume {session}"),
                    None => invocation,
                };
                Block::Status {
                    text: tf(
                        if self.failure_at_startup {
                            "Could not open this Session; draft kept. Exit and run: {command}"
                        } else {
                            "Disconnected; draft kept. Exit and run: {command}"
                        },
                        &[("command", &resume)],
                    ),
                    tone: Tone::Muted,
                }
            } else {
                Block::Status {
                    text: t("Cannot open this Session; draft kept.").to_owned(),
                    tone: Tone::Muted,
                }
            };
            frame.commits.push(chunk(&render_block(
                &status,
                width,
                &self.palette,
                &self.markdown,
                self.fullscreen,
            )));
            self.record(status);
        }

        let mut live = tail;
        if self.session_id.is_empty()
            && self.prompt.is_none()
            && let Some(url) = &self.expired_dim_plan_url
        {
            live.extend(gutter_text(
                STATUS_MARK,
                t("Your Dim plan has expired; Dim-hosted models are unavailable"),
                width,
                &self.palette.warning,
            ));
            live.extend(gutter_text(
                STATUS_MARK,
                &tf("Renew your Dim plan: {url}", &[("url", url)]),
                width,
                &self.palette.muted,
            ));
        }
        if let Some(running) = self.shell.as_ref().filter(|_| self.prompt.is_none()) {
            let (output, total) = running.tail(SHELL_PREVIEW_LINES);
            let status = if self.failure.is_some() {
                t("Disconnected; command outcome unknown").to_owned()
            } else {
                tf(
                    "Running… · Ctrl+C to interrupt · {seconds}s",
                    &[("seconds", &running.started.elapsed().as_secs().to_string())],
                )
            };
            let rows = render_shell(
                &running.command,
                running.private,
                &output,
                total - output.len(),
                Some((&status, &self.palette.muted)),
                width,
                &self.palette,
            );
            live.push(String::new());
            live.extend(
                rows.into_iter()
                    .map(|r| format!("{}{r}", " ".repeat(MARGIN))),
            );
        }
        frame.dock = live.len();
        if self.prompt.is_none() {
            let queued: Vec<_> = self
                .snapshot
                .as_ref()
                .into_iter()
                .flat_map(|snapshot| &snapshot.queued)
                .filter(|input| input.held)
                .map(|input| {
                    (
                        input.id.clone(),
                        format!(
                            "{} · {}",
                            t("Held"),
                            input.display.as_deref().unwrap_or(&input.text)
                        ),
                    )
                })
                .collect();
            self.queue_rows = if queued.is_empty() {
                0
            } else {
                self.queue_rows.max(queued.len().min(QUEUE_MAX_ROWS))
            };
            if self.queue_rows > 0 {
                let key = match self.default_send_mode {
                    SubmitMode::Queue => "Ctrl+S",
                    SubmitMode::Steer => "Enter",
                };
                let hint = tf(QUEUE_HINT, &[("key", key)]);
                live.extend(queue_strip(
                    &queued,
                    self.queue_rows,
                    cols,
                    &self.palette,
                    &hint,
                ));
            }
        }
        let side = match self.snapshot.as_ref().and_then(|s| s.side.as_ref()) {
            Some(side) if self.prompt.is_none() => {
                let most = (size.1 as usize / 3).max(1);
                let reply = side_reply(
                    side,
                    (cols, most),
                    self.shown_tool_detail(),
                    self.account_issuer.as_deref(),
                    &|row| {
                        let session = &self.snapshot.as_ref().expect("side snapshot").session_id;
                        if self.thinking_deferred(session, &side.id, row) {
                            return None;
                        }
                        let expanded = self
                            .thinking_choices
                            .get(&(session.clone(), side.id.clone()))
                            .and_then(|choices| choices.get(&row.row_id))
                            .copied()
                            .unwrap_or(self.shown_thinking_detail() == Detail::Expanded);
                        Some((
                            if expanded {
                                Detail::Expanded
                            } else {
                                Detail::Collapsed
                            },
                            self.excerpt(session, &side.id, row).to_owned(),
                            self.panel_thought_key(row),
                        ))
                    },
                    &self.palette,
                    &self.markdown,
                );
                self.side_rows = self.side_rows.max(reply.live.len()).min(most);
                Some(side_panel(side, reply, self.side_rows, cols, &self.palette))
            }
            Some(_) => None,
            None => {
                self.side_rows = 0;
                None
            }
        };
        let (side_above, side_below) = if self.fullscreen {
            (side, None)
        } else {
            (None, side.map(|panel| panel.live))
        };
        if let Some(panel) = side_above {
            let margin = " ".repeat(MARGIN);
            frame.thought_rows = panel
                .thought_rows
                .into_iter()
                .map(|(row, columns, key, body)| {
                    (
                        live.len() + row,
                        columns.start + MARGIN..columns.end + MARGIN,
                        key,
                        body,
                    )
                })
                .collect();
            live.extend(panel.live.into_iter().map(|row| format!("{margin}{row}")));
        }
        frame.anchor = live.len();
        let live_budget = crate::ui::render::live_row_budget(
            size.1 as usize,
            if self.fullscreen {
                crate::ui::render::fullscreen::MIN_VIEW_ROWS
            } else {
                crate::ui::render::screen::MIN_HISTORY_ROWS as usize
            },
        );
        let status_rows = 1;
        let input_budget = live_budget
            .saturating_sub(
                3 + status_rows
                    + if self.composer.palette_open()
                        && (!self.fullscreen || !self.composer.slash_palette_open())
                    {
                        3
                    } else {
                        0
                    },
            )
            .max(1);
        live.push(self.activity_row(cols, &mut frame));
        let status = (self.prompt.is_none() && self.running()).then(|| {
            let started = self.run_started.unwrap_or_else(Instant::now);
            let elapsed = started.elapsed();
            let beat = (elapsed.as_millis() / PULSE.as_millis()) as usize;
            let pulse = PULSE_FRAMES[beat % PULSE_FRAMES.len()];
            let retry = self
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.retry.as_ref());
            if let Some(retry) = retry {
                let seconds = crate::projection::retry_seconds(retry.retry_at_ms);
                let reason = crate::projection::failure_phrase(retry.kind, retry.reason.as_deref());
                if seconds == 0 {
                    let full = format!(
                        "{pulse} {}",
                        tf(
                            "Waiting for the provider · {reason} · Esc stops",
                            &[("reason", &reason)]
                        )
                    );
                    return (full, format!("{pulse} {}", t("Waiting for the provider")));
                }
                let full = format!(
                    "{pulse} {}",
                    tf(
                        "Retrying {attempt}/{max} in {seconds} s · {reason} · Esc stops",
                        &[
                            ("attempt", &retry.attempt.to_string()),
                            ("max", &retry.max_attempts.to_string()),
                            ("seconds", &seconds.to_string()),
                            ("reason", &reason),
                        ]
                    )
                );
                let essential = format!(
                    "{pulse} {}",
                    tf(
                        "Retrying {attempt}/{max} in {seconds} s",
                        &[
                            ("attempt", &retry.attempt.to_string()),
                            ("max", &retry.max_attempts.to_string()),
                            ("seconds", &seconds.to_string()),
                        ]
                    )
                );
                return (full, essential);
            }
            let running_tool = self.snapshot.as_ref().and_then(|snapshot| {
                snapshot
                    .rows
                    .iter()
                    .rev()
                    .find(|row| row.kind == RowKind::ToolCall && row.pending)
                    .and_then(|row| crate::ui::transcript::tool_group::activity_label(row))
            });
            let thinking = self.snapshot.as_ref().is_some_and(|snapshot| {
                snapshot.rows.iter().any(|row| {
                    row.kind == RowKind::Thinking
                        && row.streaming
                        && !row.text.trim().is_empty()
                        && !self.thinking_deferred(&snapshot.session_id, &snapshot.focus, row)
                })
            });
            let text = match running_tool {
                Some(tool) => format!("{pulse} {tool}  {}", format_elapsed(elapsed)),
                None => {
                    let label = if thinking {
                        "thinking…  {elapsed}"
                    } else {
                        "working…  {elapsed}"
                    };
                    format!(
                        "{pulse} {}",
                        tf(label, &[("elapsed", &format_elapsed(elapsed))])
                    )
                }
            };
            (text.clone(), text)
        });
        let inner = cols.saturating_sub(MARGIN + 6).max(1);
        let shell = self.composer.shell();
        let prompt = match shell {
            Some(shell) => format!("{} ", shell.prefix()),
            None if self.fullscreen => String::new(),
            None => "\u{203a} ".to_owned(),
        };
        let prompt = prompt.as_str();
        let prompt_width = prompt.chars().count();
        let text_width = inner.saturating_sub(prompt_width).max(1);
        let p = &self.palette;
        self.composer.set_context(self.context());
        let mut rows: Vec<String> = Vec::new();
        let shell_color = match shell {
            Some(Shell::Private) => &p.muted,
            _ => &p.warning,
        };
        let prompt_color = if self.prompt.is_some() {
            &p.faint
        } else if shell.is_some() {
            shell_color
        } else {
            &p.accent
        };
        let command_entry = self.command_entry_open();
        let palette_overlay = self.fullscreen
            && self.composer.slash_palette_open()
            && (self.prompt.is_none() || command_entry);
        let line_title_visible = self.line_title_visible();
        let (cursor_row, cursor_col, task_row_offset, task_col_offset, task_width, task_row_count) =
            if line_title_visible {
                let title_focused = self.line_title_focused();
                let title_label = t("Title (optional)");
                let task_label = t("Task");
                let marker = "\u{203a} ";
                let marker_width = 2;
                let label_width = width_of(title_label).max(width_of(task_label));
                let inline = label_width + 2 + marker_width + 12 <= inner;
                let (field_start, field_width) = if inline {
                    let label_col = label_width + 2;
                    let start = label_col + marker_width;
                    (start, inner.saturating_sub(start).max(1))
                } else {
                    (marker_width, inner.saturating_sub(marker_width).max(1))
                };
                let (shown_title, title_cursor_col) = self.line_title.view(field_width);
                let title_lead = if title_focused {
                    fg(marker, prompt_color)
                } else {
                    " ".repeat(marker_width)
                };
                if inline {
                    let label_col = label_width + 2;
                    let title_pad = " ".repeat(label_col.saturating_sub(width_of(title_label)));
                    let title_label_styled =
                        fg(title_label, if title_focused { &p.text } else { &p.muted });
                    rows.push(format!(
                        "{title_label_styled}{title_pad}{title_lead}{}",
                        fg(&shown_title, &p.text)
                    ));
                } else {
                    let value = if self.line_title.is_empty() {
                        fg(&truncate_cells(title_label, field_width), &p.muted)
                    } else {
                        fg(&shown_title, &p.text)
                    };
                    rows.push(format!("{title_lead}{value}"));
                }
                let task_lead = if !title_focused {
                    fg(marker, prompt_color)
                } else {
                    " ".repeat(marker_width)
                };
                let task_prefix = if inline {
                    let label_col = label_width + 2;
                    let task_pad = " ".repeat(label_col.saturating_sub(width_of(task_label)));
                    let task_label_styled =
                        fg(task_label, if !title_focused { &p.text } else { &p.muted });
                    format!("{task_label_styled}{task_pad}{task_lead}")
                } else {
                    task_lead
                };
                let cont_indent = " ".repeat(field_start);
                let task_budget = input_budget.saturating_sub(1).max(1);
                let (task_cursor_row, task_cursor_col, task_rows) =
                    if self.composer.is_empty() || palette_overlay {
                        rows.push(format!(
                            "{task_prefix}{}",
                            fg(t(COMPOSER_PLACEHOLDER), &p.muted)
                        ));
                        (0, 0, 1)
                    } else {
                        let (input_rows, cursor) =
                            self.composer
                                .render_rows(field_width as u16, task_budget, p);
                        let count = input_rows.len();
                        for (i, row) in input_rows.into_iter().enumerate() {
                            if i == 0 {
                                rows.push(format!("{task_prefix}{row}"));
                            } else {
                                rows.push(format!("{cont_indent}{row}"));
                            }
                        }
                        (cursor.1 as usize, cursor.0 as usize, count)
                    };
                let (cursor_row, cursor_col) = if title_focused {
                    (0, field_start + title_cursor_col)
                } else {
                    (1 + task_cursor_row, field_start + task_cursor_col)
                };
                (
                    cursor_row,
                    cursor_col,
                    1,
                    field_start,
                    field_width,
                    task_rows,
                )
            } else if self.composer.is_empty() || palette_overlay {
                let offer = self
                    .suggestion
                    .as_ref()
                    .filter(|_| shell.is_none() && self.prompt.is_none() && !palette_overlay)
                    .filter(|_| cols >= 20)
                    .map(|suggestion| truncate_cells(&suggestion.text, text_width))
                    .filter(|text| !text.is_empty());
                let placeholder = match offer {
                    Some(text) => text,
                    None if shell.is_some() => t(SHELL_PLACEHOLDER).to_owned(),
                    None => t(COMPOSER_PLACEHOLDER).to_owned(),
                };
                rows.push(format!(
                    "{}{}",
                    fg(prompt, prompt_color),
                    fg(&placeholder, &p.muted)
                ));
                (0, prompt_width, 0, prompt_width, text_width, 1)
            } else {
                let (input_rows, cursor) =
                    self.composer
                        .render_rows(text_width as u16, input_budget, p);
                let count = input_rows.len();
                for (i, row) in input_rows.into_iter().enumerate() {
                    let lead = if i == 0 {
                        fg(prompt, prompt_color)
                    } else {
                        " ".repeat(prompt_width)
                    };
                    rows.push(format!("{lead}{row}"));
                }
                (
                    cursor.1 as usize,
                    prompt_width + cursor.0 as usize,
                    0,
                    prompt_width,
                    text_width,
                    count,
                )
            };
        let box_top = live.len();
        if self.prompt.is_none() && !palette_overlay {
            frame.composer = Some(Rect::new(
                (MARGIN + 2 + task_col_offset) as u16,
                (box_top + 1 + task_row_offset - frame.dock) as u16,
                task_width as u16,
                task_row_count as u16,
            ));
        }
        if self.fullscreen {
            let minimum = FULLSCREEN_COMPOSER_ROWS.min((size.1 as usize).saturating_sub(7).max(1));
            if rows.len() < minimum {
                rows.resize(minimum, String::new());
            }
        }
        let shell_title = shell.map(|shell| match shell {
            Shell::Recorded => t("! shell mode"),
            Shell::Private => t("!! shell mode · not sent to the model"),
        });
        let border = if shell.is_some() && self.prompt.is_none() {
            shell_color
        } else {
            &p.border
        };
        let edge = |edge: &str| fg(edge, border);
        let mut composer_box = boxed(&rows, cols, &edge, &|_, body| body.to_owned(), None);
        let outer = cols.saturating_sub(2 + MARGIN).max(4);
        let margin = " ".repeat(MARGIN);
        let room = outer.saturating_sub(2);
        let max_border = outer.saturating_sub(6);
        let title = shell_title
            .map(|text| (text.to_owned(), shell_color))
            .or_else(|| self.line_box_title().map(|text| (text, &p.accent)))
            .map(|(text, color)| (clip(&text, max_border).0, color))
            .filter(|(text, _)| !text.is_empty())
            .map(|(text, color)| fg(&text, color));
        let left = title.as_deref().map_or(0, |text| width_of(text) + 3);
        let model = self
            .label
            .as_ref()
            .and_then(|label| label.fitted(|text| left + width_of(text) + 3 < room))
            .map(|label| fg(&label, &p.highlight));
        if self.fullscreen
            && self.prompt.is_none()
            && let Some(model) = &model
        {
            let end = MARGIN + outer - 3;
            frame.model_label = Some((box_top, end - width_of(model)..end));
        }
        let run = status
            .as_ref()
            .map(|(full, essential)| (full.as_str(), essential.as_str()));
        let docked = self.dock_status(run, max_border).and_then(|text| {
            if width_of(&text) <= max_border {
                return Some(text);
            }
            let (mut clipped, used) = clip(&text, max_border);
            if used == 0 {
                return None;
            }
            if clipped.contains('\x1b') && !clipped.ends_with("\x1b[0m") {
                clipped.push_str("\x1b[0m");
            }
            Some(clipped)
        });
        let place = self.composer_place(docked.as_deref(), outer);
        let last = composer_box.len() - 1;
        composer_box[0] = format!(
            "{margin}{}",
            border_line(("╭", "╮"), title.as_deref(), model.as_deref(), outer, &edge)
        );
        composer_box[last] = format!(
            "{margin}{}",
            border_line(
                ("╰", "╯"),
                docked.as_deref(),
                place.as_deref(),
                outer,
                &edge
            )
        );
        let replaced = !command_entry
            && matches!(
                self.prompt,
                Some(
                    Prompt::Permission(_)
                        | Prompt::Ask(_)
                        | Prompt::Effort(_)
                        | Prompt::Exit(_)
                        | Prompt::Upgrade(_)
                        | Prompt::Fork(_)
                        | Prompt::Timeline(_)
                        | Prompt::Queue(_)
                        | Prompt::Export(_)
                        | Prompt::Report(_)
                )
            );
        if !replaced {
            live.extend(composer_box);
        }
        let native_selection = self.native_selection();
        let panel_margin = if native_selection { 0 } else { MARGIN };
        let outer = if native_selection {
            cols
        } else {
            cols.saturating_sub(2 + MARGIN).max(4)
        };
        let margin = " ".repeat(panel_margin);
        let notice_rows = if replaced {
            self.replaced_notice(cols)
        } else {
            Vec::new()
        };
        let composer_rows = if replaced {
            notice_rows.len()
        } else {
            rows.len() + 2
        };
        let panel_rows = if native_selection {
            size.1 as usize
        } else {
            live_panel_rows(live_budget, composer_rows, status_rows)
        };
        let panel_cursor = |width: usize, height: usize| match &self.prompt {
            Some(Prompt::Sessions(prompt)) => Some(prompt.cursor(width)),
            Some(Prompt::Tasks(prompt)) => Some(prompt.cursor(width)),
            Some(Prompt::Lines(prompt)) => Some(prompt.cursor(width)),
            Some(Prompt::Timeline(prompt)) => Some(prompt.cursor(width)),
            Some(Prompt::Queue(prompt)) => Some(prompt.cursor(width)),
            Some(Prompt::Export(prompt)) => Some(prompt.cursor(width)),
            Some(Prompt::Report(prompt)) => Some(prompt.cursor()),
            Some(Prompt::Models(prompt)) => Some(prompt.cursor(width)),
            Some(Prompt::Providers(prompt)) => Some(prompt.cursor(width, height)),
            Some(Prompt::Login(prompt)) => Some(prompt.cursor(width, height)),
            Some(Prompt::Settings(prompt)) => Some(prompt.cursor(width)),
            Some(Prompt::AutoReview(prompt)) => Some(prompt.cursor(width)),
            Some(Prompt::Env(prompt)) => Some(prompt.cursor(width)),
            _ if command_entry => None,
            Some(Prompt::Ask(prompt)) => Some(prompt.cursor(width, panel_rows)),
            Some(_) => Some(None),
            None => None,
        };
        if self.fullscreen {
            let budget = if native_selection {
                size.1 as usize
            } else {
                overlay_panel_rows(size.1 as usize, composer_rows)
            };
            let list_width = if native_selection {
                cols
            } else {
                cols.saturating_sub(4).min(OVERLAY_LIST_WIDTH)
            };
            frame.overlay = match &self.prompt {
                Some(Prompt::Tasks(prompt)) if prompt.shows_member() && !palette_overlay => None,
                _ if palette_overlay => {
                    let width = cols.saturating_sub(4).min(OVERLAY_PALETTE_WIDTH);
                    self.composer.palette_overlay(width, budget, p)
                }
                prompt => {
                    let rows = match prompt {
                        Some(Prompt::Devices(panel)) => Some(panel.render(list_width, budget, p)),
                        Some(Prompt::Sessions(prompt)) => {
                            Some(prompt.render(list_width, budget, p))
                        }
                        Some(Prompt::Tasks(prompt)) => Some(prompt.render(
                            list_width,
                            budget,
                            p,
                            &self.markdown,
                            self.account_issuer.as_deref(),
                        )),
                        Some(Prompt::Lines(prompt)) => {
                            Some(prompt.render(list_width, budget, p, &self.markdown))
                        }
                        Some(Prompt::Timeline(prompt)) => {
                            Some(prompt.render(list_width, budget, p))
                        }
                        Some(Prompt::Queue(prompt)) => Some(prompt.render(list_width, budget, p)),
                        Some(Prompt::Export(prompt)) => Some(prompt.render(list_width, budget, p)),
                        Some(Prompt::Report(prompt)) => Some(prompt.render(list_width, budget, p)),
                        Some(Prompt::Fork(prompt)) => Some(prompt.render(list_width, budget, p)),
                        Some(Prompt::Models(prompt)) => {
                            Some(prompt.render(list_width, budget, p, true))
                        }
                        Some(Prompt::Providers(prompt)) => {
                            Some(prompt.render(list_width, budget, p))
                        }
                        Some(Prompt::Plugins(prompt)) => Some(prompt.render(list_width, budget, p)),
                        Some(Prompt::Runtime(prompt)) => Some(prompt.render(list_width, budget, p)),
                        Some(Prompt::Management(prompt)) => {
                            Some(prompt.render(list_width, budget, p))
                        }
                        Some(Prompt::Login(prompt)) => Some(prompt.render(list_width, budget, p)),
                        Some(Prompt::Approvals(prompt)) => {
                            Some(prompt.render(list_width, budget, p))
                        }
                        Some(Prompt::Theme(prompt)) => Some(prompt.render(list_width, budget, p)),
                        Some(Prompt::Language(prompt)) => {
                            Some(prompt.render(list_width, budget, p))
                        }
                        Some(Prompt::Env(prompt)) => Some(prompt.render(list_width, budget, p)),
                        Some(Prompt::RemoteAccess(prompt)) => {
                            Some(prompt.render(list_width, budget, p))
                        }
                        Some(Prompt::Settings(prompt)) => {
                            Some(prompt.render(list_width, budget, p))
                        }
                        Some(Prompt::AutoReview(prompt)) => {
                            Some(prompt.render(list_width, budget, p))
                        }
                        _ => None,
                    };
                    let cursor = panel_cursor(list_width, budget)
                        .flatten()
                        .map(|(row, column)| (row as u16, column as u16));
                    rows.map(|rows| Overlay { rows, cursor })
                }
            };
        }
        let panel = match &self.prompt {
            _ if self.shows_member() => None,
            _ if frame.overlay.is_some() => None,
            _ if command_entry => self.composer.palette_panel(outer, panel_rows, p),
            Some(Prompt::Devices(panel)) => Some(panel.render(outer, panel_rows, p)),
            Some(Prompt::Sessions(prompt)) => Some(prompt.render(outer, panel_rows, p)),
            Some(Prompt::Tasks(prompt)) => Some(prompt.render(
                outer,
                panel_rows,
                p,
                &self.markdown,
                self.account_issuer.as_deref(),
            )),
            Some(Prompt::Lines(prompt)) => {
                Some(prompt.render(outer, panel_rows, p, &self.markdown))
            }
            Some(Prompt::Timeline(prompt)) => Some(prompt.render(outer, panel_rows, p)),
            Some(Prompt::Queue(prompt)) => Some(prompt.render(outer, panel_rows, p)),
            Some(Prompt::Export(prompt)) => Some(prompt.render(outer, panel_rows, p)),
            Some(Prompt::Report(prompt)) => Some(prompt.render(outer, panel_rows, p)),
            Some(Prompt::Fork(prompt)) => Some(prompt.render(outer, panel_rows, p)),
            Some(Prompt::Models(prompt)) => Some(prompt.render(outer, panel_rows, p, false)),
            Some(Prompt::Providers(prompt)) => Some(prompt.render(outer, panel_rows, p)),
            Some(Prompt::Plugins(prompt)) => Some(prompt.render(outer, panel_rows, p)),
            Some(Prompt::Runtime(prompt)) => Some(prompt.render(outer, panel_rows, p)),
            Some(Prompt::Management(prompt)) => Some(prompt.render(outer, panel_rows, p)),
            Some(Prompt::Login(prompt)) => Some(prompt.render(outer, panel_rows, p)),
            Some(Prompt::Approvals(prompt)) => Some(prompt.render(outer, panel_rows, p)),
            Some(Prompt::Theme(prompt)) => Some(prompt.render(outer, panel_rows, p)),
            Some(Prompt::Language(prompt)) => Some(prompt.render(outer, panel_rows, p)),
            Some(Prompt::Env(prompt)) => Some(prompt.render(outer, panel_rows, p)),
            Some(Prompt::RemoteAccess(prompt)) => Some(prompt.render(outer, panel_rows, p)),
            Some(Prompt::Settings(prompt)) => Some(prompt.render(outer, panel_rows, p)),
            Some(Prompt::AutoReview(prompt)) => Some(prompt.render(outer, panel_rows, p)),
            Some(Prompt::Exit(prompt)) => Some(prompt.render(outer, p)),
            Some(Prompt::Upgrade(prompt)) => {
                Some(prompt.render(outer, panel_rows, self.update_blocked(), p))
            }
            Some(Prompt::Permission(prompt)) => Some(prompt.render_sized(outer, panel_rows, p)),
            Some(Prompt::Ask(prompt)) => Some(prompt.render(outer, panel_rows, p)),
            Some(Prompt::Effort(prompt)) => Some(prompt.render(outer, panel_rows, p)),
            None => self
                .composer
                .palette_panel(outer, panel_rows, p)
                .or_else(|| self.composer.mention_panel(outer, p))
                .or(side_below),
        };
        let mut panel_top = live.len();
        if let Some(panel) = panel {
            let panel = panel.into_iter().map(|row| format!("{margin}{row}"));
            if !self.fullscreen && matches!(self.prompt, Some(Prompt::Tasks(_))) && !command_entry {
                panel_top = box_top;
                live.splice(panel_top..panel_top, panel);
            } else {
                live.extend(panel);
            }
        }
        live.extend(notice_rows);
        live.push(self.status_line(cols));
        let composer_cursor = (
            (box_top + 1 + cursor_row) as u16,
            (MARGIN + 2 + cursor_col).min(cols.saturating_sub(1)) as u16,
        );
        frame.cursor = match panel_cursor(outer, panel_rows) {
            None => (!replaced).then_some(composer_cursor),
            Some(_) if self.fullscreen && !matches!(self.prompt, Some(Prompt::Ask(_))) => None,
            Some(caret) => caret.map(|(row, column)| {
                (
                    (panel_top + row) as u16,
                    (panel_margin + column).min(cols.saturating_sub(1)) as u16,
                )
            }),
        };
        frame.live = live;
        if fullscreen_home_visible {
            frame.home = fullscreen_home(cols, p);
        }
        self.sync_compaction_details();
        if self.shows_member() {
            self.project_member(cols);
            let Some(Prompt::Tasks(panel)) = &self.prompt else {
                unreachable!()
            };
            let (_, bar) = panel.member_chrome(cols, &self.palette);
            frame = Frame {
                live: bar,
                ..Frame::default()
            };
        }
        frame
    }

    pub(super) fn shows_member(&self) -> bool {
        self.fullscreen
            && matches!(&self.prompt, Some(Prompt::Tasks(panel)) if panel.shows_member())
    }

    pub(super) fn active_history(&self) -> &std::collections::VecDeque<Block> {
        if self.shows_member() {
            &self.member_history
        } else {
            &self.history
        }
    }

    pub(super) fn refresh_excerpts(&mut self, now: Instant) {
        let mut present = HashSet::new();
        let delay = self.thinking_reveal_delay;
        let mut update = |session: &str, branch: &str, rows: &[std::sync::Arc<ViewRow>]| {
            for row in rows.iter().filter(|row| row.kind == RowKind::Thinking) {
                let key = (session.to_owned(), branch.to_owned(), row.row_id.clone());
                if let Some(previous) = &row.provisional_id {
                    let old = (session.to_owned(), branch.to_owned(), previous.clone());
                    if let Some(excerpt) = self.excerpts.remove(&old) {
                        self.excerpts.entry(key.clone()).or_insert(excerpt);
                    }
                    if let Some(choices) = self
                        .thinking_choices
                        .get_mut(&(session.to_owned(), branch.to_owned()))
                        && let Some(choice) = choices.remove(previous)
                    {
                        choices.entry(row.row_id.clone()).or_insert(choice);
                    }
                    if let Some(choice) = self.member_expansions.remove(previous) {
                        self.member_expansions
                            .entry(row.row_id.clone())
                            .or_insert(choice);
                    }
                }
                if !row.streaming {
                    continue;
                }
                let next = row.display.as_deref().unwrap_or_default();
                let excerpt =
                    self.excerpts
                        .entry(key.clone())
                        .or_insert_with(|| DisplayedExcerpt {
                            text: next.to_owned(),
                            next: next.to_owned(),
                            at: now,
                            first_seen: now,
                            revealed: delay.is_zero(),
                        });
                if !excerpt.revealed && now.duration_since(excerpt.first_seen) >= delay {
                    excerpt.revealed = true;
                    excerpt.text = next.to_owned();
                    excerpt.at = now;
                } else if excerpt.revealed
                    && (excerpt.text.is_empty()
                        || now.duration_since(excerpt.at) >= Duration::from_millis(500))
                    && excerpt.text != next
                {
                    excerpt.text = next.to_owned();
                    excerpt.at = now;
                }
                if excerpt.next != next {
                    excerpt.next = next.to_owned();
                }
                present.insert(key);
            }
        };
        if let Some(snapshot) = &self.snapshot {
            update(&snapshot.session_id, &snapshot.focus, &snapshot.rows);
            if let Some(side) = &snapshot.side {
                update(&snapshot.session_id, &side.id, &side.rows);
            }
        }
        if let Some(Prompt::Tasks(panel)) = &self.prompt
            && let Some(snapshot) = panel.member_snapshot()
        {
            update(&snapshot.session_id, &snapshot.focus, &snapshot.rows);
        }
        self.excerpts.retain(|key, _| present.contains(key));
    }

    pub(super) fn thinking_deferred(&self, session: &str, branch: &str, row: &ViewRow) -> bool {
        row.kind == RowKind::Thinking
            && row.streaming
            && !self.thinking_reveal_delay.is_zero()
            && self
                .thoughts
                .get(&row.row_id)
                .is_none_or(|stream| stream.written == 0)
            && self
                .excerpts
                .get(&(session.to_owned(), branch.to_owned(), row.row_id.clone()))
                .is_some_and(|excerpt| !excerpt.revealed)
    }

    pub(super) fn excerpt<'a>(&'a self, session: &str, branch: &str, row: &'a ViewRow) -> &'a str {
        self.excerpts
            .get(&(session.to_owned(), branch.to_owned(), row.row_id.clone()))
            .map_or_else(
                || row.display.as_deref().unwrap_or_default(),
                |excerpt| excerpt.text.as_str(),
            )
    }

    pub(super) fn panel_thought_key(&self, row: &ViewRow) -> String {
        let snapshot = self.snapshot.as_ref().expect("side snapshot");
        serde_json::to_string(&(
            &snapshot.session_id,
            &snapshot.side.as_ref().expect("side line").id,
            self.thinking_gesture,
            &row.row_id,
        ))
        .expect("thinking identity is JSON")
    }

    pub(super) fn click_panel_thought(&mut self, key: &str, body: bool) -> bool {
        if !self.panel_thought(key, body) {
            return false;
        }
        let snapshot = self.snapshot.as_ref().expect("validated side snapshot");
        let side = snapshot.side.as_ref().expect("validated side line");
        let row = side
            .rows
            .iter()
            .find(|row| self.panel_thought_key(row) == key)
            .expect("validated thought");
        let shown_thinking = self.shown_thinking_detail();
        let choices = self
            .thinking_choices
            .entry((snapshot.session_id.clone(), side.id.clone()))
            .or_default();
        let expanded = choices
            .get(&row.row_id)
            .copied()
            .unwrap_or(shown_thinking == Detail::Expanded);
        choices.insert(row.row_id.clone(), !body && !expanded);
        self.thinking_gesture += 1;
        true
    }

    pub(super) fn project_member(&mut self, cols: usize) {
        let Some(Prompt::Tasks(panel)) = &self.prompt else {
            return;
        };
        let Some(snapshot) = panel.member_snapshot() else {
            return;
        };
        let (title, _) = panel.member_chrome(cols, &self.palette);
        self.member_history.clear();
        self.member_history.push_back(Block::Boundary(title));
        if snapshot.rows.is_empty() {
            self.member_history
                .push_back(Block::Note(t("No conversation yet").to_owned()));
        }
        for (index, row) in snapshot.rows.iter().enumerate() {
            if row.kind == RowKind::ToolCall && !opens_group(&snapshot.rows, index) {
                continue;
            }
            if self.thinking_deferred(&snapshot.session_id, &snapshot.focus, row) {
                continue;
            }
            let detail = if row.kind == RowKind::Thinking {
                match self.member_expansions.get(&row.row_id) {
                    Some(true) => Detail::Expanded,
                    Some(false) => Detail::Collapsed,
                    None => self.shown_thinking_detail(),
                }
            } else {
                self.shown_tool_detail()
            };
            let mut block = match row.kind {
                RowKind::ToolCall => Block::ToolGroup(project_fullscreen_group(
                    &group_rows(&snapshot.rows, index),
                    self.shown_tool_detail(),
                    Some(&self.member_choices),
                )),
                RowKind::StreamingAssistant => Block::Assistant(row.text.clone()),
                RowKind::Thinking => Block::Thinking {
                    source_id: row.row_id.clone(),
                    text: if detail == Detail::Expanded {
                        row.text.clone()
                    } else {
                        String::new()
                    },
                    excerpt: self
                        .excerpt(&snapshot.session_id, &snapshot.focus, row)
                        .to_owned(),
                    elapsed_ms: row.elapsed_ms,
                    expanded: detail == Detail::Expanded,
                    streamed: false,
                },
                _ => project_row(
                    &snapshot.rows,
                    index,
                    detail,
                    self.account_issuer.as_deref(),
                ),
            };
            if let Some(expanded) = self.member_expansions.get(&row.row_id) {
                match &mut block {
                    Block::Thinking { expanded: open, .. }
                    | Block::Hook { expanded: open, .. }
                    | Block::MemberResult { expanded: open, .. }
                    | Block::Compaction { expanded: open, .. }
                    | Block::Error { expanded: open, .. } => *open = *expanded,
                    _ => {}
                }
            }
            self.member_history.push_back(block);
        }
        self.member_rewrites += 1;
    }

    pub(super) fn arm_window(&mut self) -> bool {
        if !self.awaiting_window {
            return true;
        }
        let Some(snapshot) = &self.snapshot else {
            return false;
        };
        if !snapshot.history_complete && snapshot.window_error.is_none() {
            return false;
        }
        self.awaiting_window = false;
        if !snapshot.history_complete {
            return true;
        }
        let messages: Vec<usize> = snapshot
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.kind.is_message())
            .map(|(i, _)| i)
            .collect();
        let hidden = messages.len().saturating_sub(HISTORY_WINDOW);
        self.window_floor = if hidden > 0 { messages[hidden] } else { 0 };
        self.history_floor = self.window_floor;
        self.load_more = true;
        self.window_messages = messages.len() - hidden;
        true
    }

    pub(super) fn reveal_hold_floor(&self) -> usize {
        let Some(snapshot) = &self.snapshot else {
            return 0;
        };
        for (index, row) in snapshot.rows.iter().enumerate().skip(self.window_floor) {
            if row.kind == RowKind::AssistantMessage
                && let Some(&(_, shown)) = self.revealed.get(&row.row_id)
                && shown < row.text.len()
            {
                return index + 1;
            }
        }
        usize::MAX
    }

    pub(super) fn settlement_unpublished(&self, row: &ViewRow) -> bool {
        !row.streaming && self.thoughts.contains_key(&row.row_id)
    }

    pub(super) fn thought_frames(
        &mut self,
        width: usize,
        hold_floor: usize,
    ) -> HashMap<String, ThoughtFrame> {
        self.thought_frames_mode(width, hold_floor, false)
    }

    pub(super) fn thought_frames_mode(
        &mut self,
        width: usize,
        hold_floor: usize,
        reflow: bool,
    ) -> HashMap<String, ThoughtFrame> {
        let mut frames = HashMap::new();
        let Some(snapshot) = &self.snapshot else {
            return frames;
        };
        if self.fullscreen {
            return frames;
        }
        let expanded = self.shown_thinking_detail() == Detail::Expanded;
        let markdown = &self.markdown;
        let p = &self.palette;
        let render = |source: &str, width: usize| thinking_body_rows(source, width, p, markdown);
        for (index, row) in snapshot.rows.iter().enumerate().skip(self.window_floor) {
            if index >= hold_floor {
                break;
            }
            if row.kind != RowKind::Thinking
                || self.thinking_deferred(&snapshot.session_id, &snapshot.focus, row)
                || (row.text.trim().is_empty()
                    && self
                        .thoughts
                        .get(&row.row_id)
                        .is_none_or(|stream| stream.written == 0))
            {
                continue;
            }
            if let Some(previous) = &row.provisional_id
                && let Some(stream) = self.thoughts.remove(previous)
            {
                self.thoughts.insert(row.row_id.clone(), stream);
            }
            if !(row.streaming && expanded) && !self.thoughts.contains_key(&row.row_id) {
                continue;
            }
            if row.streaming && !expanded {
                continue;
            }
            if row.streaming && row.replaceable {
                continue;
            }
            let elapsed_ms = if row.streaming { None } else { row.elapsed_ms };
            if !expanded {
                let stream =
                    self.thoughts
                        .entry(row.row_id.clone())
                        .or_insert_with(|| ThoughtStream {
                            planner: StreamPlanner::with_fence_factory(thought_fence_factory(
                                markdown.clone(),
                                p.clone(),
                            ))
                            .without_batch_sources(),
                            ..ThoughtStream::default()
                        });
                let source = Block::Thinking {
                    source_id: row.row_id.clone(),
                    text: crate::sanitize::safe(&row.text),
                    excerpt: row.display.clone().unwrap_or_default(),
                    elapsed_ms,
                    expanded: false,
                    streamed: true,
                };
                let rows = render_block(&source, width, p, markdown, false);
                let stable = rows.len();
                let new = &rows[stream.written.min(stable)..stable];
                let commit = if new.is_empty() {
                    String::new()
                } else if stream.written > 0 {
                    pad_block(new)
                } else {
                    chunk(new)
                };
                let written = stable + usize::from(stream.written == 0 && !new.is_empty());
                frames.insert(
                    row.row_id.clone(),
                    ThoughtFrame {
                        written,
                        commit,
                        source,
                        tail: Vec::new(),
                        committed_end: None,
                    },
                );
                continue;
            }
            if reflow && self.settlement_unpublished(row) {
                let block_index = self.thoughts[&row.row_id]
                    .block
                    .and_then(|id| id.checked_sub(self.dropped));
                let source = block_index.map_or_else(
                    || Block::Thinking {
                        source_id: row.row_id.clone(),
                        text: String::new(),
                        excerpt: row.display.clone().unwrap_or_default(),
                        elapsed_ms: None,
                        expanded,
                        streamed: true,
                    },
                    |index| self.history[index].clone(),
                );
                frames.insert(
                    row.row_id.clone(),
                    ThoughtFrame {
                        written: 0,
                        commit: String::new(),
                        source,
                        tail: Vec::new(),
                        committed_end: None,
                    },
                );
                continue;
            }
            let stream = self
                .thoughts
                .entry(row.row_id.clone())
                .or_insert_with(|| ThoughtStream {
                    planner: StreamPlanner::with_fence_factory(thought_fence_factory(
                        markdown.clone(),
                        p.clone(),
                    ))
                    .without_batch_sources(),
                    ..ThoughtStream::default()
                });
            if stream.seed != self.stream_seed {
                stream.restart_input();
                stream.assembled = 0;
                stream.seen_revision = 0;
                stream.seed = self.stream_seed;
            }

            if row.text_revision != stream.seen_revision {
                let mut clean = String::new();
                let mut sanitizer = crate::sanitize::Sanitizer::default();
                sanitizer.extend(&mut clean, &row.text);
                let clean_len = clean.len();
                let committed = stream
                    .block
                    .and_then(|block| block.checked_sub(self.dropped))
                    .and_then(|index| match self.history.get(index) {
                        Some(Block::Thinking { text, .. }) => {
                            text.get(..stream.assembled.min(text.len()))
                        }
                        _ => None,
                    });
                let rewindable = committed.is_some_and(|committed| {
                    !committed.is_empty()
                        && clean.len() >= committed.len()
                        && clean.starts_with(committed)
                });
                let retracted_prefix = committed.is_some_and(|committed| {
                    clean.len() < committed.len() && committed.starts_with(&clean)
                });
                if rewindable || committed.is_none_or(str::is_empty) {
                    let base = stream.base.min(clean_len);
                    stream.input = clean.split_off(base);
                    stream.base = base;
                } else if retracted_prefix && !row.streaming {
                    stream.input = clean;
                    stream.base = 0;
                } else {
                    let committed = committed.unwrap_or("");
                    let resume_at = stream.planner.restart_from(
                        self.stream_seed,
                        &row.row_id,
                        committed,
                        &clean,
                        row.text_revision,
                        width,
                    );
                    if resume_at > 0 {
                        stream.input = clean.split_off(resume_at);
                        stream.base = resume_at;
                        stream.restart = false;
                        stream.assembled = resume_at;
                        let index = stream
                            .block
                            .and_then(|block| block.checked_sub(self.dropped));
                        if let Some(index) = index
                            && let Some(Block::Thinking {
                                text, source_id, ..
                            }) = self.history.get_mut(index)
                        {
                            text.truncate(resume_at);
                            *source_id = row.row_id.clone();
                        }
                    } else {
                        stream.restart_input();
                        stream.input = clean;
                    }
                }
                stream.sanitizer = sanitizer;
                stream.raw_fed = row.text.len();
                stream.seen_revision = row.text_revision;
                stream.assembled = stream.assembled.min(clean_len);
            } else {
                debug_assert!(
                    row.text.len() >= stream.raw_fed,
                    "row {} shrank without a revision bump: {} < {}",
                    row.row_id,
                    row.text.len(),
                    stream.raw_fed,
                );
                if row.text.len() < stream.raw_fed {
                    stream.restart_input();
                }
            }
            if row.text.len() > stream.raw_fed {
                stream
                    .sanitizer
                    .extend(&mut stream.input, &row.text[stream.raw_fed..]);
                stream.raw_fed = row.text.len();
            }
            let input_len = stream.base + stream.input.len();
            let block = TextBlock {
                id: row.row_id.as_str(),
                text: stream.input.as_str(),
                base: stream.base,
                revision: stream.seen_revision,
            };
            let plan = if row.streaming {
                stream
                    .planner
                    .plan(self.stream_seed, &[block], &[], width, &render)
            } else {
                stream
                    .planner
                    .plan(self.stream_seed, &[], &[block], width, &render)
            };
            let pending = stream.planner.pending(&row.row_id);
            let trim_floor = pending
                .as_ref()
                .map_or(usize::MAX, |pending| pending.trim_floor);
            let (stable_len, pending_text, pending_written, tail_cache) = match pending {
                Some(pending) => (
                    pending.stable_len,
                    pending.text.to_owned(),
                    pending.written,
                    pending.tail_rows.map(|rows| rows.to_vec()),
                ),
                None => (input_len, String::new(), 0, None),
            };
            let floor = trim_floor
                .min(stream.assembled)
                .min(input_len)
                .min(row.text.len());
            if floor > stream.base {
                stream.input.drain(..floor - stream.base);
                stream.base = floor;
            }
            let mut batches: Vec<&crate::ui::transcript::stream::Batch> =
                plan.active.iter().collect();
            if !row.streaming
                && let Some(batch) = plan.finalized.get(&row.row_id)
            {
                batches.push(batch);
            }
            let mut body: Vec<String> = Vec::new();
            for batch in batches.into_iter().filter(|batch| !batch.lines.is_empty()) {
                body.extend(batch.lines.iter().cloned());
            }
            if !row.streaming && (stream.written == 0 || stream.restart) && body.is_empty() {
                body = thinking_body_rows(&crate::sanitize::safe(&row.text), width, p, markdown);
            }
            let mut lines: Vec<String> = Vec::new();
            let opens = stream.written == 0 && (!body.is_empty() || !row.streaming);
            if opens {
                lines.extend(thinking_open_rows(width, p));
            }
            lines.append(&mut body);
            if !row.streaming
                && let Some(ms) = row.elapsed_ms
            {
                lines.extend(thinking_elapsed_rows(ms, width, p));
            }
            let commit = if lines.is_empty() {
                String::new()
            } else if stream.written == 0 {
                chunk(&lines)
            } else {
                pad_block(&lines)
            };
            let written = stream.written
                + lines.len()
                + usize::from(stream.written == 0 && !lines.is_empty());
            let source = Block::Thinking {
                source_id: row.row_id.clone(),
                text: String::new(),
                excerpt: row.display.clone().unwrap_or_default(),
                elapsed_ms,
                expanded,
                streamed: true,
            };
            let tail = if !row.streaming {
                Vec::new()
            } else {
                let mut tail_rows: Vec<String> = Vec::new();
                if written == 0 {
                    tail_rows.extend(thinking_open_rows(width, p));
                }
                match tail_cache {
                    Some(rows) => tail_rows.extend(rows),
                    None => tail_rows.extend(
                        thinking_tail_rows(&pending_text, width, p, markdown)
                            .into_iter()
                            .skip(pending_written),
                    ),
                }
                tail_rows
            };
            frames.insert(
                row.row_id.clone(),
                ThoughtFrame {
                    written,
                    commit,
                    source,
                    tail,
                    committed_end: Some(stable_len),
                },
            );
        }
        self.thoughts.retain(|id, stream| {
            snapshot
                .rows
                .iter()
                .any(|row| row.row_id == *id && (stream.written > 0 || !row.text.trim().is_empty()))
        });
        frames
    }

    pub(super) fn transcript(
        &mut self,
        width: usize,
    ) -> (Vec<String>, Vec<(Block, Placement)>, Vec<String>) {
        self.tail_thoughts.clear();
        if !self.arm_window() {
            return (Vec::new(), Vec::new(), Vec::new());
        }
        let Some(snapshot) = &self.snapshot else {
            return (Vec::new(), Vec::new(), Vec::new());
        };
        let rows_view: Vec<std::sync::Arc<ViewRow>> = snapshot.rows.clone();
        let window_error = snapshot.window_error.clone();
        let session_id = snapshot.session_id.clone();
        let focus = snapshot.focus.clone();

        let is_message = |row: &ViewRow| row.kind.is_message();
        let floor = self.window_floor;

        enum LiveItem {
            Text(String),
            Thinking(usize),
            Tool(usize),
            Row(usize),
        }
        let mut live_text: Vec<TextBlock> = Vec::new();
        let mut live_items: Vec<LiveItem> = Vec::new();
        let mut settled_assistant: Vec<TextBlock> = Vec::new();
        let mut settled: Vec<(usize, String)> = Vec::new();
        let mut pending_messages: Vec<(usize, String)> = Vec::new();
        let mut tail_hooks: Vec<(usize, String, String)> = Vec::new();
        let mut tail_messages: HashSet<String> = HashSet::new();
        let mut held = false;
        let mut hold_index = rows_view.len();
        for (index, row) in rows_view.iter().enumerate() {
            if index < floor || held {
                continue;
            }
            let text = row.text.as_str();
            match row.kind {
                RowKind::StreamingAssistant => {
                    let shown = self.shown(&row.row_id);
                    live_text.push(TextBlock {
                        id: &row.row_id,
                        text: &text[..shown.min(text.len())],
                        base: 0,
                        revision: 0,
                    });
                    live_items.push(LiveItem::Text(row.row_id.clone()));
                }
                RowKind::Thinking
                    if self.thinking_deferred(&session_id, &focus, row)
                        || (row.text.trim().is_empty()
                            && self
                                .thoughts
                                .get(&row.row_id)
                                .is_none_or(|stream| stream.written == 0)) => {}
                RowKind::Thinking if row.streaming => {
                    live_items.push(LiveItem::Thinking(index));
                }
                RowKind::ToolCall if !opens_group(&rows_view, index) => {}
                RowKind::ToolCall
                    if group_rows(&rows_view, index)
                        .iter()
                        .any(|call| call.pending) =>
                {
                    live_items.push(LiveItem::Tool(index));
                }
                RowKind::Compaction
                    if row
                        .compaction
                        .as_ref()
                        .is_some_and(|c| c.state == CompactionState::Running) =>
                {
                    live_items.push(LiveItem::Row(index));
                }
                RowKind::UserMessage if row.pending && !self.fullscreen => {
                    live_items.push(LiveItem::Row(index));
                    tail_messages.insert(row.row_id.clone());
                    pending_messages.push((index, row.row_id.clone()));
                }
                RowKind::HookContext
                    if row
                        .parent_row
                        .as_deref()
                        .is_some_and(|parent| tail_messages.contains(parent)) =>
                {
                    live_items.push(LiveItem::Row(index));
                    tail_hooks.push((
                        index,
                        row.row_id.clone(),
                        row.parent_row.clone().expect("a hook row names its parent"),
                    ));
                }
                RowKind::AssistantMessage => match self.revealed.get(&row.row_id) {
                    Some(&(_, shown)) if shown < text.len() => {
                        live_text.push(TextBlock {
                            id: &row.row_id,
                            text: &text[..shown],
                            base: 0,
                            revision: 0,
                        });
                        live_items.push(LiveItem::Text(row.row_id.clone()));
                        held = true;
                        hold_index = hold_index.min(index + 1);
                    }
                    _ => {
                        settled_assistant.push(TextBlock {
                            id: &row.row_id,
                            text,
                            base: 0,
                            revision: 0,
                        });
                        settled.push((index, row.row_id.clone()));
                    }
                },
                _ => settled.push((index, row.row_id.clone())),
            }
        }

        let mut forced: HashSet<usize> = HashSet::new();
        let mut forced_rows: HashSet<String> = HashSet::new();
        if let Some(last) = settled.last().map(|(index, _)| *index) {
            for (index, id) in pending_messages.iter().filter(|(index, _)| *index < last) {
                settled.push((*index, id.clone()));
                forced.insert(*index);
                forced_rows.insert(id.clone());
            }
            for (index, id, parent) in &tail_hooks {
                if forced_rows.contains(parent) {
                    settled.push((*index, id.clone()));
                    forced.insert(*index);
                }
            }
        }
        live_items.retain(|item| !matches!(item, LiveItem::Row(at) if forced.contains(at)));
        settled.sort_by_key(|(index, _)| *index);
        let settled_ids: Vec<String> = settled.into_iter().map(|(_, id)| id).collect();
        let thought_frames = self.thought_frames(width, hold_index);
        let p = &self.palette;

        let markdown = &self.markdown;
        let render = |source: &str, width: usize| markdown.render(source, width, 0);
        let commit_plan = self.commits.plan(&settled_ids, || {
            rows_view.iter().any(|row| row.branch_id.is_some())
        });
        let fresh = commit_plan.fresh;
        settled_assistant.retain(|b| fresh.iter().any(|id| id == b.id));
        let mut plan = self.planner.plan(
            self.stream_seed,
            &live_text,
            &settled_assistant,
            width,
            &render,
        );
        let mut commits: Vec<String> = Vec::new();
        let mut sources: Vec<(Block, Placement)> = Vec::new();
        let global = self.tool_detail;
        let tool_detail = self.shown_tool_detail();
        let thinking_detail = self.shown_thinking_detail();
        let choices = self.tool_choices.get(&self.tool_scope());
        let thinking_choices = self.thinking_choices.get(&self.tool_scope());
        let detail_of = |index: usize| match rows_view[index].kind {
            RowKind::Thinking => thinking_detail,
            RowKind::ToolCall => tool_detail,
            _ => global,
        };
        let streamed = |batch: crate::ui::transcript::stream::Batch| {
            let placement = if batch.continues {
                Placement::Continue
            } else {
                Placement::Stream
            };
            let text = if batch.continues {
                pad_block(&batch.lines)
            } else {
                chunk(&batch.lines)
            };
            let source = batch.source.map(|s| Block::Assistant(s.text));
            (text, source.map(|source| (source, placement)))
        };
        let draw = |index: usize,
                    finalized: Option<crate::ui::transcript::stream::Batch>|
         -> (String, Option<(Block, Placement)>) {
            if let Some(thought) = thought_frames.get(&rows_view[index].row_id) {
                return (
                    thought.commit.clone(),
                    Some((
                        thought.source.clone(),
                        Placement::Thought {
                            id: rows_view[index].row_id.clone(),
                            finished: true,
                            written: thought.written,
                            committed_end: thought.committed_end,
                        },
                    )),
                );
            }
            match (rows_view[index].kind, finalized) {
                (RowKind::AssistantMessage, Some(batch)) if batch.lines.is_empty() => {
                    (String::new(), None)
                }
                (RowKind::AssistantMessage, Some(batch)) => streamed(batch),
                _ => {
                    let mut block = project_row(
                        &rows_view,
                        index,
                        detail_of(index),
                        self.account_issuer.as_deref(),
                    );
                    if self.fullscreen
                        && let Block::Thinking {
                            source_id,
                            expanded,
                            ..
                        } = &mut block
                        && let Some(choice) =
                            thinking_choices.and_then(|choices| choices.get(source_id))
                    {
                        *expanded = *choice;
                    }
                    if self.fullscreen && rows_view[index].kind == RowKind::ToolCall {
                        block = Block::ToolGroup(project_fullscreen_group(
                            &group_rows(&rows_view, index),
                            tool_detail,
                            choices,
                        ));
                    }
                    if forced.contains(&index)
                        && let Block::User { pending, .. } = &mut block
                    {
                        *pending = false;
                    }
                    if self.fullscreen && matches!(block, Block::ToolGroup(_)) {
                        return (String::new(), Some((block, Placement::New)));
                    }
                    let lines = render_block(&block, width, p, markdown, self.fullscreen);
                    if lines.is_empty() {
                        return (String::new(), None);
                    }
                    (chunk(&lines), Some((block, Placement::New)))
                }
            }
        };
        if let Some((start, end)) = self.history_request.take() {
            let len = rows_view.len();
            let (start, end) = (start.min(len), end.min(len));
            let count = rows_view[start..end]
                .iter()
                .filter(|r| is_message(r))
                .count();
            let header = tf(
                "Earlier history · {id} · {count} messages",
                &[
                    ("id", self.session_id.get(..8).unwrap_or(&self.session_id)),
                    ("count", &count.to_string()),
                ],
            );
            commits.push(chunk(&[fg(&truncate_cells(&header, width), &p.muted)]));
            sources.push((Block::Note(header), Placement::New));
            for index in start..end {
                if rows_view[index].kind == RowKind::ToolCall && !opens_group(&rows_view, index) {
                    continue;
                }
                if let (text, Some(source)) = draw(index, None) {
                    commits.push(text);
                    sources.push(source);
                }
            }
        }
        for id in fresh {
            let Some(index) = rows_view.iter().position(|r| r.row_id == id) else {
                continue;
            };
            if let (text, Some(source)) = draw(index, plan.finalized.remove(&id)) {
                commits.push(text);
                sources.push(source);
            }
        }
        for batch in plan.active {
            if let (text, Some(source)) = streamed(batch) {
                commits.push(text);
                sources.push(source);
            }
        }

        let pad = " ".repeat(MARGIN);
        let mut tail: Vec<String> = Vec::new();
        let mut tail_groups = Vec::new();
        let mut tail_thoughts = Vec::new();
        for item in &live_items {
            let rows: Vec<String> = match item {
                LiveItem::Text(id) => match self.planner.pending(id) {
                    Some(pending) if pending.diagram => {
                        let lines = pending.text.lines().count().saturating_sub(1);
                        let lead = "    ";
                        vec![
                            format!("{lead}{}", fg("mermaid", &p.faint)),
                            format!(
                                "{lead}{}",
                                fg(
                                    &tf(
                                        "drawing diagram… {count} lines",
                                        &[("count", &lines.to_string())]
                                    ),
                                    &p.muted
                                )
                            ),
                        ]
                    }
                    Some(pending) if !pending.text.trim().is_empty() => {
                        let written = pending.written;
                        let rows = render_open(pending.text, pending.open_fence, &|text| {
                            render(text, width)
                        });
                        if written > 0 {
                            tail.extend(
                                rows.into_iter().skip(written).map(|r| format!("{pad}{r}")),
                            );
                            continue;
                        }
                        rows
                    }
                    _ => Vec::new(),
                },
                LiveItem::Thinking(index) => {
                    let row = &rows_view[*index];
                    if let Some(thought) = thought_frames.get(&row.row_id) {
                        if !thought.commit.is_empty() {
                            commits.push(thought.commit.clone());
                            sources.push((
                                thought.source.clone(),
                                Placement::Thought {
                                    id: row.row_id.clone(),
                                    finished: false,
                                    written: thought.written,
                                    committed_end: thought.committed_end,
                                },
                            ));
                        }
                        if thought.written > 0 {
                            tail.extend(thought.tail.iter().map(|r| format!("{pad}{r}")));
                            continue;
                        }
                        thought.tail.clone()
                    } else {
                        let expanded = thinking_choices
                            .filter(|_| self.fullscreen)
                            .and_then(|choices| choices.get(&row.row_id))
                            .copied()
                            .unwrap_or(self.shown_thinking_detail() == Detail::Expanded);
                        live_thinking(
                            if expanded {
                                &row.text
                            } else {
                                self.excerpt(&session_id, &focus, row)
                            },
                            expanded,
                            width,
                            p,
                            markdown,
                        )
                    }
                }
                LiveItem::Tool(index) => {
                    let rows = group_rows(&rows_view, *index);
                    let group = if self.fullscreen {
                        project_fullscreen_group(&rows, tool_detail, choices)
                    } else {
                        project_group(&rows, tool_detail)
                    };
                    let activity = if self.fullscreen {
                        PULSE_FRAMES[self.last_pulse as usize % PULSE_FRAMES.len()]
                    } else {
                        RUNNING_MARK
                    };
                    let (rendered, offsets) = lay_out_group(&group, width, p, activity);
                    tail_groups.push((tail.len() + 1, group, offsets));
                    rendered
                }
                LiveItem::Row(index) => render_block(
                    &project_row(
                        &rows_view,
                        *index,
                        detail_of(*index),
                        self.account_issuer.as_deref(),
                    ),
                    width,
                    p,
                    markdown,
                    self.fullscreen,
                ),
            };
            if rows.is_empty() {
                continue;
            }
            if self.fullscreen
                && let LiveItem::Thinking(index) = item
            {
                tail_thoughts.push((
                    tail.len() + 1..tail.len() + 1 + rows.len(),
                    rows_view[*index].row_id.clone(),
                ));
            }
            tail.push(String::new());
            tail.extend(rows.into_iter().map(|r| format!("{pad}{r}")));
        }
        self.tail_groups = tail_groups;
        self.tail_thoughts = tail_thoughts;
        if let Some(error) = window_error.as_deref() {
            let block = Block::Status {
                text: format!(
                    "{}: {}",
                    t("Branch history failed; reopen to retry"),
                    crate::sanitize::safe_line(error)
                ),
                tone: Tone::Warning,
            };
            let rows = render_block(&block, width, p, markdown, self.fullscreen);
            tail.push(String::new());
            tail.extend(rows.into_iter().map(|r| format!("{pad}{r}")));
        }
        (commits, sources, tail)
    }

    pub(super) fn rearm_window(&mut self) {
        self.window_floor = 0;
        self.history_floor = 0;
        self.load_more = false;
        self.window_messages = 0;
        self.history_request = None;
        self.awaiting_window = true;
    }

    pub(super) fn switch_line(&mut self, line: String, manual: bool) {
        self.release_compaction_details();
        self.planner.reset();
        self.thoughts.clear();
        self.commits = CommitState::default();
        self.answered.clear();
        self.runs = Runs::default();
        self.window_floor = 0;
        self.history_floor = 0;
        self.load_more = false;
        self.reveal_pending = false;
        self.landing = None;
        self.window_messages = 0;
        self.history_request = None;
        self.awaiting_window = true;
        self.pending_line = Some(line);
        if manual {
            self.line_draft = None;
            self.line_title.clear();
            if let Some((opening, _)) = &mut self.palette_line_stash {
                *opening = None;
            }
        }
        if matches!(self.prompt, Some(Prompt::Fork(_))) {
            self.prompt = None;
        }
        self.card_blocks.clear();
        self.message_blocks.clear();
        if self.fullscreen {
            self.dropped += self.history.len();
            self.history.clear();
            self.result_blocks.clear();
            self.stream_block = None;
            self.jump = Some(Jump::Bottom);
        }
    }

    pub(super) fn show_workspace(&mut self, cwd: Option<&str>) {
        let cwd = cwd.unwrap_or(&self.cwd_key);
        if self.target.as_ref().is_some_and(|t| t.address.is_some()) {
            self.composer.set_remote_cwd(cwd);
            self.workspace = crate::sanitize::safe_line(cwd);
            self.git_head = None;
            self.branch = None;
            return;
        }
        self.workspace = crate::ui::tilde(cwd);
        self.composer
            .name_root(Path::new(cwd) != Path::new(&self.cwd_key));
        self.git_head = git_head(cwd);
        self.branch = self.git_head.as_deref().and_then(git_branch);
    }

    pub(super) fn switch_session(&mut self, session_id: String, kind: SwitchKind) {
        self.copying = None;
        self.copied = None;
        if !self.session_id.is_empty() {
            self.sent_files.clear();
        }
        if kind != SwitchKind::New {
            self.switches.end(kind);
        }
        self.report_error = None;
        self.release_compaction_details();
        self.startup_session = None;
        let first = self.session_id.is_empty();
        if first
            && kind == SwitchKind::New
            && self
                .snapshot
                .as_ref()
                .is_none_or(|shown| shown.session_id.is_empty())
        {
            self.session_id = session_id;
            self.awaiting_window = true;
            return;
        }
        self.expand_all = None;
        self.member_choices.clear();
        self.member_expansions.clear();
        if session_id.is_empty()
            && let Some(label) = &mut self.label
        {
            label.effort = None;
        }
        if session_id.is_empty() {
            self.tool_mode = crate::client::configure::saved_tool_mode(&self.home)
                .unwrap_or_else(|| "normal".into());
            self.tool_mode_effective = self.tool_mode.clone();
        }
        self.session_id = session_id;
        self.session_envs = None;
        self.planner.reset();
        self.thoughts.clear();
        self.commits = CommitState::default();
        self.answered.clear();
        match self.prompt.take() {
            Some(Prompt::Upgrade(dialog)) => self.upgrade = Some(dialog),
            Some(prompt @ Prompt::Report(_)) => self.prompt = Some(prompt),
            _ => {}
        }
        self.snapshot = None;
        self.reopen_upgrade();
        self.runs = Runs::default();
        self.notified_tasks.clear();
        self.window_floor = 0;
        self.history_floor = 0;
        self.load_more = false;
        self.reveal_pending = false;
        self.landing = None;
        self.window_messages = 0;
        self.history_request = None;
        self.awaiting_window = !self.session_id.is_empty();
        self.pending_line = None;
        self.pending_boundary = match kind {
            SwitchKind::New if first => None,
            kind => Some(kind),
        };
        self.composer.clear();
        if let Some(pending) = &mut self.send_now {
            pending.draft_lost = true;
            pending.draft = None;
            pending.in_composer = false;
            pending.restore_on_return = false;
        }
        self.unsent_send_now.clear();
        self.line_draft = None;
        self.line_title.clear();
        self.palette_line_stash = None;
        self.suggestion = None;
        if let Some(text) = self.fork_draft.take()
            && kind == SwitchKind::Forked
        {
            self.composer.set_draft(&text);
        } else if let Some(drafts) = self.startup_draft.take()
            && kind == SwitchKind::Resumed
        {
            self.restore_update_drafts(drafts);
        }
        self.card_blocks.clear();
        self.message_blocks.clear();
        if self.fullscreen {
            self.dropped += self.history.len();
            self.history.clear();
            self.result_blocks.clear();
            self.stream_block = None;
            self.banner_committed = false;
            self.jump = Some(Jump::Bottom);
        }
    }

    pub(super) fn timeline(&mut self, row_id: &str, action: TimelineAction) {
        let Some(snapshot) = &self.snapshot else {
            self.set_notice(t("No active session"));
            return;
        };
        let Some(index) = snapshot.rows.iter().position(|row| row.row_id == row_id) else {
            return;
        };
        let (text, cut, branch) = (
            snapshot.rows[index].text.clone(),
            snapshot.rows[index].cut,
            snapshot.rows[index].branch_id.clone(),
        );
        match action {
            TimelineAction::Jump => self.jump_to(index),
            TimelineAction::Edit => self.set_draft(&text),
            TimelineAction::Quote => self.quote_into_composer(&text),
            TimelineAction::Branch => {
                if let Some(at) = cut {
                    self.draft_line(branch.as_deref(), at, &text);
                }
            }
            TimelineAction::Fork => {
                if let Some(at) = cut {
                    self.ask_fork(branch.as_deref(), at, text.clone(), Some(text));
                }
            }
        }
    }

    pub(super) fn jump_to(&mut self, index: usize) {
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        let row_id = snapshot.rows[index].row_id.clone();
        if self.fullscreen {
            if index < self.window_floor {
                self.rebuild_window(index);
            }
            self.landing = Some(LandingTarget { row_id, pick: true });
        } else if index < self.history_floor {
            self.history_request = Some((index, self.history_floor));
            self.history_floor = index;
            debug_assert!(self.history_floor <= self.window_floor);
            self.load_more = true;
        } else {
            self.set_notice(t("Already on screen above; /tui jumps to it"));
        }
    }

    pub(super) fn reveal_earlier(&mut self) -> bool {
        let Some(snapshot) = &self.snapshot else {
            return false;
        };
        let floor = self.history_floor.min(snapshot.rows.len());
        if floor == 0 {
            if !self.commits.inherited_reordered() {
                return false;
            }
            self.rebuild_window(0);
            if !self.fullscreen {
                self.banner_committed = false;
                self.request_reflow();
            }
            return true;
        }
        let start = snapshot.rows[..floor]
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, row)| row.kind.is_message())
            .nth(HISTORY_WINDOW - 1)
            .map_or(0, |(i, _)| i);
        if !self.fullscreen {
            self.rebuild_window(start);
            self.banner_committed = false;
            self.request_reflow();
            return true;
        }
        self.landing = snapshot.rows[floor..]
            .iter()
            .find(|row| row.kind == RowKind::UserMessage && row.line.is_none())
            .map(|row| LandingTarget {
                row_id: row.row_id.clone(),
                pick: false,
            });
        if self.landing.is_none() {
            self.jump = Some(Jump::Top);
        }
        self.rebuild_window(start);
        true
    }

    pub(super) fn show_earlier(&mut self, report_start: bool) {
        if self.history_request.is_some() || self.reveal_earlier() {
            return;
        }
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        match snapshot.earlier {
            Earlier::Unread => {
                self.host.send(Command::Earlier {
                    line: self.target_line(),
                    session: self.target_session(),
                    report_start,
                });
                self.reveal_pending = true;
            }
            Earlier::Reading => self.reveal_pending = true,
            Earlier::AtStart => {
                if report_start {
                    self.set_notice(t("Beginning of conversation"));
                }
            }
        }
    }

    pub(super) fn hidden_messages(&self) -> usize {
        let Some(snapshot) = &self.snapshot else {
            return 0;
        };
        snapshot.rows[..self.history_floor.min(snapshot.rows.len())]
            .iter()
            .filter(|row| row.kind.is_message())
            .count()
    }

    pub(super) fn redraw_window(&mut self) {
        if !self.awaiting_window {
            self.rebuild_window(self.history_floor.min(self.window_floor));
        }
    }

    pub(super) fn rebuild_window(&mut self, floor: usize) {
        self.planner.reset();
        self.thoughts.clear();
        self.commits = CommitState::default();
        self.window_floor = floor;
        self.history_floor = floor;
        self.history_request = None;
        self.load_more = true;
        self.card_blocks.clear();
        self.message_blocks.clear();
        self.dropped += self.history.len();
        self.history.clear();
        self.result_blocks.clear();
        self.stream_block = None;
    }

    pub(super) fn follow_floors(&mut self, previous: Option<&ViewSnapshot>) {
        if self.awaiting_window {
            return;
        }
        let (Some(previous), Some(snapshot)) = (previous, &self.snapshot) else {
            return;
        };
        let index_of = |id: &str| {
            snapshot
                .rows
                .iter()
                .position(|row| row.row_id == id || row.provisional_id.as_deref() == Some(id))
        };
        let moved = |floor: usize| -> usize {
            let Some(rows) = previous.rows.get(floor..).filter(|rows| !rows.is_empty()) else {
                return floor.min(snapshot.rows.len());
            };
            if let Some(index) = index_of(&rows[0].row_id) {
                return index;
            }
            let present: std::collections::HashSet<&str> = snapshot
                .rows
                .iter()
                .flat_map(|row| {
                    std::iter::once(row.row_id.as_str()).chain(row.provisional_id.as_deref())
                })
                .collect();
            rows.iter()
                .find(|row| present.contains(row.row_id.as_str()))
                .and_then(|row| index_of(&row.row_id))
                .unwrap_or(0)
        };
        self.window_floor = moved(self.window_floor.min(previous.rows.len()));
        self.history_floor = moved(self.history_floor.min(previous.rows.len()));
        debug_assert!(
            self.history_floor <= self.window_floor,
            "history_floor ({}) exceeded window_floor ({})",
            self.history_floor,
            self.window_floor
        );
    }

    pub(super) fn block_of(&self, row: &ViewRow) -> Option<usize> {
        self.history
            .iter()
            .rposition(|block| {
                matches!(
                    block,
                    Block::User { text, cut, branch, .. }
                        if *cut == row.cut && *text == row.text && branch == &row.branch_id
                )
            })
            .map(|index| self.dropped + index)
    }

    pub(super) fn record(&mut self, mut source: Block) {
        if let Block::MemberResult { label, body, .. } = &source
            && let Some(snapshot) = &self.snapshot
            && let Some(row) = snapshot.rows.iter().find(|row| {
                row.kind == RowKind::MemberResult
                    && row.text == *body
                    && row.display == *label
                    && !self.result_blocks.values().any(|id| id == &row.row_id)
            })
        {
            self.result_blocks
                .insert(self.dropped + self.history.len(), row.row_id.clone());
        }
        if let Block::Compaction {
            target,
            detail: Some(detail),
            branch,
            ..
        } = &mut source
            && let Some(snapshot) = &self.snapshot
        {
            let branch = branch.clone();
            *target = Some(crate::model::view::CompactionTarget {
                session_id: snapshot.session_id.clone(),
                branch_id: branch.clone().unwrap_or_else(|| snapshot.focus.clone()),
                event_id: detail.event_id.clone(),
                sequence: detail.sequence,
                inherited: branch.is_some(),
            });
        }
        self.history.push_back(source);
        if self.history.len() > HISTORY_MAX_BLOCKS {
            self.history.pop_front();
            self.result_blocks.remove(&self.dropped);
            self.dropped += 1;
        }
    }

    pub(super) fn set_tool_open(&mut self, node: String, open: bool, cols: usize) {
        self.tool_gesture += 1;
        if self.shows_member() {
            self.member_choices.insert(node, open);
            self.project_member(cols);
            return;
        }
        self.tool_choices
            .entry(self.tool_scope())
            .or_default()
            .insert(node, open);
        self.refresh_tool_choices();
        self.sync_tool_origins();
    }

    pub(super) fn click(&mut self, block: Option<usize>, row: usize, cols: usize) -> bool {
        if let Some(hit) = self.tool_group_at(block, row, Layout::new(cols)) {
            let target = hit
                .offsets
                .disclosure_at(hit.group, hit.row)
                .map(|(node, open)| (node, !open))
                .or_else(|| {
                    hit.offsets
                        .body_disclosure_at(hit.group, hit.row)
                        .map(|(node, _)| (node, false))
                });
            if let Some((node, open)) = target {
                self.set_tool_open(node.to_owned(), open, cols);
                return true;
            }
        }
        let Some(id) = block else {
            let Some((source_id, start)) = self.live_thought(row) else {
                return false;
            };
            let header = row == start;
            let source_id = source_id.to_owned();
            let scope = self.tool_scope();
            let shown_thinking = self.shown_thinking_detail();
            let choices = self.thinking_choices.entry(scope).or_default();
            let expanded = choices
                .get(&source_id)
                .copied()
                .unwrap_or(shown_thinking == Detail::Expanded);
            if !header && !expanded {
                return false;
            }
            choices.insert(source_id, header && !expanded);
            self.thinking_gesture += 1;
            return true;
        };
        if row != 1 && self.thinking_body(block, cols, row).is_none() {
            return false;
        }
        self.thinking_gesture += 1;
        if self.shows_member() {
            let Some(Prompt::Tasks(panel)) = &self.prompt else {
                return false;
            };
            let Some(snapshot) = panel.member_snapshot() else {
                return false;
            };
            let Some(source) = id.checked_sub(1).and_then(|at| {
                snapshot
                    .rows
                    .iter()
                    .enumerate()
                    .filter(|(index, row)| {
                        row.kind != RowKind::ToolCall || opens_group(&snapshot.rows, *index)
                    })
                    .nth(at)
                    .map(|(_, row)| row.row_id.clone())
            }) else {
                return false;
            };
            let Some(
                Block::Thinking { expanded, .. }
                | Block::Hook { expanded, .. }
                | Block::MemberResult { expanded, .. }
                | Block::Compaction { expanded, .. }
                | Block::Error { expanded, .. },
            ) = self.member_history.get_mut(id)
            else {
                return false;
            };
            *expanded = !*expanded;
            self.member_expansions.insert(source, *expanded);
            self.member_rewrites += 1;
            return true;
        }
        let index = id.checked_sub(self.dropped);
        let scope = self.tool_scope();
        match index.and_then(|index| self.history.get_mut(index)) {
            Some(Block::Compaction {
                expanded,
                text,
                detail,
                ..
            }) => {
                expanded.toggle();
                if !*expanded && detail.is_some() {
                    *text = "".into();
                }
            }
            Some(Block::Thinking {
                source_id,
                expanded,
                ..
            }) => {
                *expanded = row == 1 && !*expanded;
                self.thinking_choices
                    .entry(scope)
                    .or_default()
                    .insert(source_id.clone(), *expanded);
            }
            Some(
                Block::Hook { expanded, .. }
                | Block::MemberResult { expanded, .. }
                | Block::Error { expanded, .. },
            ) => expanded.toggle(),
            _ => return false,
        }
        self.mark_rewritten(id);
        self.sync_compaction_details();
        true
    }

    pub(super) fn live_thought(&self, row: usize) -> Option<(&str, usize)> {
        if self.shows_member() {
            return None;
        }
        let (rows, source_id) = self
            .tail_thoughts
            .iter()
            .find(|(rows, _)| rows.contains(&row))?;
        self.snapshot
            .as_ref()?
            .rows
            .iter()
            .any(|source| {
                source.row_id == *source_id && source.streaming && source.kind == RowKind::Thinking
            })
            .then_some((source_id.as_str(), rows.start))
    }

    pub(super) fn tool_scope(&self) -> (String, String) {
        (
            self.session_id.clone(),
            self.snapshot
                .as_ref()
                .map_or(ROOT_BRANCH_ID, |snapshot| snapshot.focus.as_str())
                .to_owned(),
        )
    }

    pub(super) fn tool_group_at<'a>(
        &'a self,
        block: Option<usize>,
        row: usize,
        layout: Layout<'a>,
    ) -> Option<ToolHit<'a>> {
        if let Some(id) = block {
            let Block::ToolGroup(group) =
                self.active_history().get(id.checked_sub(self.dropped())?)?
            else {
                return None;
            };
            return Some(ToolHit {
                group,
                row: row.checked_sub(1)?,
                start: 1,
                offsets: layout.offsets(group, &self.palette),
            });
        }
        if self.shows_member() {
            return None;
        }
        self.tail_groups
            .iter()
            .rev()
            .find_map(|(start, group, offsets)| {
                Some(ToolHit {
                    group,
                    row: row.checked_sub(*start)?,
                    start: *start,
                    offsets: std::borrow::Cow::Borrowed(offsets),
                })
            })
    }

    pub(super) fn thinking_body(
        &self,
        block: Option<usize>,
        cols: usize,
        row: usize,
    ) -> Option<(String, usize)> {
        let (source_id, header) = match block {
            Some(block) => {
                let index = block.checked_sub(self.dropped())?;
                let Block::Thinking {
                    source_id,
                    expanded: true,
                    ..
                } = self.active_history().get(index)?
                else {
                    return None;
                };
                if row < 2 || row >= self.rows(index, cols).len() {
                    return None;
                }
                (source_id.as_str(), 1)
            }
            None => {
                let (source_id, start) = self.live_thought(row)?;
                if row == start
                    || !self
                        .thinking_choices
                        .get(&self.tool_scope())
                        .and_then(|choices| choices.get(source_id))
                        .copied()
                        .unwrap_or(self.shown_thinking_detail() == Detail::Expanded)
                {
                    return None;
                }
                (source_id, start)
            }
        };
        Some((
            serde_json::to_string(&(
                self.tool_scope(),
                self.member_target.as_ref(),
                self.thinking_gesture,
                source_id,
            ))
            .expect("thinking identity is JSON"),
            header,
        ))
    }

    pub(super) fn refresh_tool_choices(&mut self) {
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        let choices = self.tool_choices.get(&self.tool_scope());
        let mut openings = HashMap::new();
        for (index, row) in snapshot.rows.iter().enumerate() {
            if opens_group(&snapshot.rows, index) {
                openings.entry(group_id(row)).or_insert(index);
            }
        }
        let mut changed = Vec::new();
        for (at, block) in self.history.iter().enumerate() {
            let Block::ToolGroup(group) = block else {
                continue;
            };
            let Some(&index) = openings.get(&group.id) else {
                continue;
            };
            let rows = group_rows(&snapshot.rows, index);
            let fresh = if self.fullscreen {
                project_fullscreen_group(&rows, self.shown_tool_detail(), choices)
            } else {
                project_group(&rows, self.shown_tool_detail())
            };
            if fresh != *group {
                changed.push((at, fresh))
            }
        }
        for (at, group) in changed {
            self.history[at] = Block::ToolGroup(group);
            self.mark_rewritten(self.dropped + at);
        }
    }

    pub(super) fn mark_rewritten(&mut self, id: usize) {
        self.rewrites += 1;
        self.rewrite_log.push_back(id);
        if self.rewrite_log.len() > REWRITE_LOG_CAPACITY {
            self.rewrite_log.pop_front();
        }
    }

    pub(super) fn set_fullscreen(&mut self, on: bool) {
        self.reveal_pending = false;
        self.fullscreen = on;
        if on {
            self.redraw_window();
        } else {
            self.refresh_tool_choices();
            for block in &mut self.history {
                if let Block::Compaction {
                    expanded,
                    text,
                    detail,
                    ..
                } = block
                {
                    *expanded = self.tool_detail == Detail::Expanded;
                    if !*expanded && detail.is_some() {
                        *text = "".into();
                    }
                }
            }
            self.sync_compaction_details();
            self.settle_committed_messages();
        }
        self.request_reflow();
    }

    pub(super) fn settle_committed_messages(&mut self) {
        for index in std::mem::take(&mut self.message_blocks) {
            let Some(at) = index.checked_sub(self.dropped) else {
                continue;
            };
            let Some(Block::User {
                text,
                display,
                cut,
                branch,
                ..
            }) = self.history.get(at).cloned()
            else {
                continue;
            };
            self.history[at] = Block::User {
                text,
                display,
                cut,
                branch,
                pending: false,
            };
        }
    }

    pub(super) fn refresh_messages(&mut self) {
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        let mut changed = Vec::new();
        for (id, source) in &self.result_blocks {
            let Some(Block::MemberResult { label, .. }) = id
                .checked_sub(self.dropped)
                .and_then(|index| self.history.get_mut(index))
            else {
                continue;
            };
            if let Some(row) = snapshot.rows.iter().find(|row| row.row_id == *source)
                && *label != row.display
            {
                *label = row.display.clone();
                changed.push(*id);
            }
        }
        let settled: Vec<usize> = self
            .message_blocks
            .iter()
            .copied()
            .filter(|index| {
                let Some(Block::User {
                    text,
                    cut,
                    branch,
                    pending: true,
                    ..
                }) = index
                    .checked_sub(self.dropped)
                    .and_then(|at| self.history.get(at))
                else {
                    return false;
                };
                snapshot.rows.iter().any(|row| {
                    row.kind == RowKind::UserMessage
                        && row.cut == *cut
                        && row.text == *text
                        && &row.branch_id == branch
                        && !row.pending
                })
            })
            .collect();
        for id in &changed {
            self.mark_rewritten(*id);
        }
        if !self.fullscreen {
            if !changed.is_empty() {
                self.request_reflow();
            }
            return;
        }
        for index in settled {
            let Some(at) = index.checked_sub(self.dropped) else {
                continue;
            };
            if let Some(Block::User { pending, .. }) = self.history.get_mut(at) {
                *pending = false;
                self.mark_rewritten(index);
            }
        }
        self.message_blocks.retain(|index| {
            index
                .checked_sub(self.dropped)
                .and_then(|at| self.history.get(at))
                .is_some_and(|block| matches!(block, Block::User { pending: true, .. }))
        });
    }

    pub(super) fn refresh_cards(&mut self) {
        if !self.fullscreen || self.card_blocks.is_empty() {
            return;
        }
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        let mut changed = Vec::new();
        let mut open = Vec::new();
        for id in &self.card_blocks {
            let Some(Block::ToolGroup(group)) = id
                .checked_sub(self.dropped)
                .and_then(|index| self.history.get(index))
            else {
                continue;
            };
            let Some(mut index) = snapshot.rows.iter().position(|row| {
                row.member
                    .as_ref()
                    .is_some_and(|card| group.cards.first() == Some(&card.task.id))
            }) else {
                continue;
            };
            while !opens_group(&snapshot.rows, index) {
                index -= 1;
            }
            let rows = group_rows(&snapshot.rows, index);
            if rows
                .iter()
                .filter_map(|row| row.member.as_ref())
                .any(|card| {
                    card.task.finished.is_none()
                        || card
                            .task
                            .agent_id
                            .as_ref()
                            .is_some_and(|id| snapshot.pending_agent_names.contains(id))
                })
            {
                open.push(*id);
            }
            let fresh = project_fullscreen_group(
                &rows,
                self.shown_tool_detail(),
                self.tool_choices.get(&self.tool_scope()),
            );
            if fresh != *group {
                changed.push((*id, fresh));
            }
        }
        self.card_blocks = open;
        for (id, group) in changed {
            if let Some(block) = id
                .checked_sub(self.dropped)
                .and_then(|index| self.history.get_mut(index))
            {
                *block = Block::ToolGroup(group);
                self.mark_rewritten(id);
            }
        }
    }

    pub(super) fn open_tasks(&mut self, category: Option<ActivityChip>) {
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        let preselect = category.and_then(|category| {
            snapshot.tasks.iter().find(|task| {
                task.finished.is_none()
                    && matches!(task.kind, TaskKind::Member(_))
                        == (category == ActivityChip::Subagents)
            })
        });
        let panel = TasksPanel::new(snapshot, preselect.map(|task| task.id.as_str()));
        let projection_id = snapshot.projection_id;
        self.open_prompt(Prompt::Tasks(panel));
        self.host.send(Command::TaskHistory { projection_id });
    }

    pub(super) fn open_card(&mut self, request_event_id: &str) {
        if request_event_id == LOAD_MORE {
            self.show_earlier(true);
            return;
        }
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        if snapshot
            .lines
            .iter()
            .any(|line| line.id == request_event_id)
        {
            self.host
                .send(Command::FocusLine(request_event_id.to_owned()));
            return;
        }
        let Some(card) = snapshot.rows.iter().find_map(|row| {
            row.member
                .as_ref()
                .filter(|card| card.task.id == request_event_id)
        }) else {
            self.set_notice(t("That delegation is no longer in this transcript"));
            return;
        };
        let mut panel = TasksPanel::new(snapshot, None);
        match panel.open_card(card.task.clone()) {
            Effect::Notice(text) => self.set_notice(text),
            _ => self.prompt = Some(Prompt::Tasks(panel)),
        }
    }

    pub(super) fn banner_version(&self) -> String {
        #[cfg(test)]
        if let Some(version) = self.banner_version {
            return version.to_owned();
        }
        dim_agent_capabilities::build::current()
    }

    pub(super) fn rows(&self, index: usize, cols: usize) -> Vec<String> {
        raw_rows(&self.render_source(&self.active_history()[index], cols)).collect()
    }

    pub(super) fn render_source(&self, source: &Block, cols: usize) -> String {
        let width = cols.saturating_sub(2 + MARGIN).max(1);
        match source {
            Block::Banner => banner(
                cols,
                &self.palette,
                &self.workspace,
                self.branch.as_deref().unwrap_or(t("Not available")),
                &self.banner_version(),
            ),
            Block::ToolGroup(group) if self.fullscreen => chunk(&render_group(
                group,
                width,
                &self.palette,
                PULSE_FRAMES[self.last_pulse as usize % PULSE_FRAMES.len()],
            )),
            block => chunk(&render_block(
                block,
                width,
                &self.palette,
                &self.markdown,
                self.fullscreen,
            )),
        }
    }

    pub(super) fn reflow_history(&mut self, cols: usize) -> Vec<String> {
        let width = cols.saturating_sub(2 + MARGIN).max(1);
        let hold_floor = self.reveal_hold_floor();
        let frames = self.thought_frames_mode(width, hold_floor, true);
        for (id, frame) in &frames {
            self.assemble_thought_source(id, &frame.source, frame.committed_end);
        }
        let frames: HashMap<String, (crate::ui::transcript::block::Block, bool, usize)> = frames
            .into_iter()
            .map(|(id, frame)| {
                let assembled = self
                    .thoughts
                    .get(&id)
                    .and_then(|stream| stream.block)
                    .and_then(|block| block.checked_sub(self.dropped))
                    .and_then(|index| self.history.get(index));
                let committed = matches!(
                    assembled,
                    Some(Block::Thinking { text, .. }) if !text.is_empty()
                );
                let rows = match assembled {
                    Some(source) if committed => {
                        raw_rows(&self.render_source(source, cols)).count()
                    }
                    _ => 0,
                };
                (id, (frame.source, committed, rows))
            })
            .collect();
        let dropped = self.dropped;
        let mut syncs = Vec::new();
        for (id, stream) in &mut self.thoughts {
            let sync = match frames.get(id) {
                Some((_, _, rows))
                    if stream
                        .block
                        .and_then(|id| id.checked_sub(dropped))
                        .is_some() =>
                {
                    *rows
                }
                Some((_, committed, rows)) if stream.block.is_none() && *committed => *rows,
                _ => 0,
            };
            syncs.push((id.clone(), sync));
        }
        for (id, written) in syncs {
            if let Some((source, _, _)) = frames.get(&id)
                && written > 0
                && self
                    .thoughts
                    .get(&id)
                    .is_some_and(|stream| stream.block.is_none())
            {
                self.record(source.clone());
                let block = self.dropped + self.history.len() - 1;
                self.mark_rewritten(block);
                if let Some(stream) = self.thoughts.get_mut(&id) {
                    stream.block = Some(block);
                }
            }
            if let Some((source, _, _)) = frames.get(&id)
                && let Some(stream) = self.thoughts.get_mut(&id)
                && let Some(index) = stream.block.and_then(|id| id.checked_sub(self.dropped))
                && matches!(source, Block::Thinking { .. })
                && let (
                    Block::Thinking {
                        excerpt,
                        elapsed_ms,
                        expanded,
                        ..
                    },
                    Block::Thinking {
                        excerpt: e,
                        elapsed_ms: ms,
                        expanded: ex,
                        ..
                    },
                ) = (&mut self.history[index], source)
            {
                *excerpt = e.clone();
                *elapsed_ms = *ms;
                *expanded = *ex;
            }
            if let Some(stream) = self.thoughts.get_mut(&id) {
                stream.written = written;
            }
        }
        let mut chunks = Vec::new();
        let mut rows = 0;
        for (index, source) in self.history.iter().enumerate().rev() {
            if self.thoughts.iter().any(|(id, stream)| {
                stream.block == Some(self.dropped + index) && !frames.contains_key(id)
            }) {
                continue;
            }
            if matches!(source, Block::Thinking { text, .. } if text.is_empty()) {
                continue;
            }
            let chunk: Vec<String> = raw_rows(&self.render_source(source, cols)).collect();
            rows += chunk.len();
            chunks.push(chunk);
            if rows >= REWRITE_MAX_ROWS {
                break;
            }
        }
        let mut out: Vec<String> = chunks.into_iter().rev().flatten().collect();
        let excess = out.len().saturating_sub(REWRITE_MAX_ROWS);
        out.drain(..excess);
        out
    }

    pub(super) fn slot(&self) -> Option<String> {
        match &self.notice {
            Some((text, _)) => Some(text.clone()),
            None if self.reconnecting => Some(t("Reconnecting to App Server…").to_owned()),
            None if self.failure.is_some() => Some(
                t(if self.failure_at_startup {
                    "Could not open this Session · draft kept"
                } else {
                    "Disconnected · draft kept"
                })
                .to_owned(),
            ),
            None => match &self.snapshot {
                Some(s) if !s.questions.is_empty() => Some(t("answer required").to_owned()),
                Some(s) if !s.approvals.is_empty() => Some(t("permission required").to_owned()),
                _ if let Some(pending) = self
                    .deliveries
                    .get(&self.upload_scope(&self.session_id, &self.target_line())) =>
                {
                    Some(
                        t(if pending.in_flight {
                            "Submitting attachments"
                        } else {
                            "Delivery unconfirmed · Enter on an empty draft to check and retry"
                        })
                        .to_owned(),
                    )
                }
                _ if self.preparing_draft.is_some() => {
                    Some(t("Preparing attachments · Ctrl+C to cancel").to_owned())
                }
                _ => None,
            },
        }
    }

    pub(super) fn activity_snapshot(&self) -> Option<&ViewSnapshot> {
        let task_list_open = self.fullscreen
            && matches!(&self.prompt, Some(Prompt::Tasks(panel)) if panel.shows_list());
        self.snapshot.as_ref().filter(|_| {
            (self.prompt.is_none() || task_list_open)
                && !self.composer.palette_open()
                && !self.composer.mention_open()
        })
    }

    pub(super) fn activity_row(&self, cols: usize, frame: &mut Frame) -> String {
        let Some(snapshot) = self.activity_snapshot() else {
            return String::new();
        };
        let (mut tasks, mut members) = (0, 0);
        for task in snapshot.tasks.iter().filter(|task| task.finished.is_none()) {
            match task.kind {
                TaskKind::Member(_) => members += 1,
                TaskKind::Command(_) | TaskKind::Workflow(_) => tasks += 1,
            }
        }
        let mut row = String::new();
        let mut column = MARGIN + 1;
        let pulse = TASK_PULSE_FRAMES[self.task_pulse.1];
        for (kind, count, mark, single, plural) in [
            (
                ActivityChip::Tasks,
                LoopCount::Known(tasks),
                pulse,
                "1 task",
                "{count} tasks",
            ),
            (
                ActivityChip::Subagents,
                LoopCount::Known(members),
                pulse,
                "1 subagent",
                "{count} subagents",
            ),
            (
                ActivityChip::Loops,
                snapshot.active_loops,
                "↻",
                "1 loop",
                "{count} loops",
            ),
        ] {
            let label = match count {
                LoopCount::Hidden | LoopCount::Known(0) => continue,
                LoopCount::Known(1) => t(single).to_owned(),
                LoopCount::Known(count) => tf(plural, &[("count", &count.to_string())]),
                LoopCount::Unavailable => t("Loops unavailable").to_owned(),
            };
            let separator = if column == MARGIN + 1 { "" } else { " · " };
            let start = column + display_width(separator);
            let end = start + display_width(mark) + 1 + display_width(&label);
            if end > cols.saturating_sub(2) {
                continue;
            }
            if row.is_empty() {
                row.push_str(&" ".repeat(column));
            } else {
                row.push_str(&fg(separator, &self.palette.muted));
            }
            row.push_str(&fg(&format!("{mark} {label}"), &self.palette.activity));
            if self.fullscreen {
                frame.activity_chips.push((frame.anchor, start..end, kind));
            }
            column = end;
        }
        row
    }

    pub(super) fn context_label(&self) -> Option<String> {
        let reading = self.context?;
        let mut label = format!(
            "{} / {}",
            format_tokens(reading.input as f64),
            format_tokens(reading.window as f64)
        );
        if self.context_near() {
            label.push_str(" · ");
            label.push_str(t("near the compaction threshold"));
        }
        Some(label)
    }

    pub(super) fn context_near(&self) -> bool {
        self.context.is_some_and(ContextReading::near_threshold)
    }

    pub(super) fn goal_label(&self) -> Option<&'static str> {
        match self.snapshot.as_ref()?.goal.as_ref()?.status {
            crate::model::goal::Status::Active => Some(t("◎ goal active")),
            crate::model::goal::Status::Paused(_) => Some(t("◎ goal paused")),
            _ => None,
        }
    }

    pub(super) fn dock_status(&self, run: Option<(&str, &str)>, budget: usize) -> Option<String> {
        let p = &self.palette;
        let slot = self.slot().map(|slot| {
            let color = if self.notice.is_some() {
                &p.highlight
            } else {
                &p.muted
            };
            fg(&slot, color)
        });
        let mut optional: Vec<String> = Vec::new();
        if let Some(goal) = self.goal_label() {
            optional.push(fg(goal, &p.muted));
        }
        if let Some(context) = self.context_label() {
            let color = if self.context_near() {
                &p.warning
            } else {
                &p.muted
            };
            optional.push(fg(&context, color));
        }
        let join = |run: Option<&str>, optional: &[String]| {
            let mut parts: Vec<String> = Vec::new();
            if let Some(run) = run {
                parts.push(fg(run, &p.activity));
            }
            parts.extend(slot.clone());
            parts.extend(optional.iter().cloned());
            (!parts.is_empty()).then(|| parts.join("  "))
        };
        let (full, essential) = run.map_or((None, None), |(full, essential)| {
            (Some(full), Some(essential))
        });
        let mut candidates = vec![join(full, &optional)];
        for keep in (0..=optional.len()).rev() {
            candidates.push(join(essential, &optional[..keep]));
        }
        for keep in (0..=optional.len()).rev() {
            candidates.push(join(None, &optional[..keep]));
        }
        candidates
            .into_iter()
            .flatten()
            .find(|text| width_of(text) <= budget)
            .or_else(|| {
                if slot.is_some() {
                    join(None, &[])
                } else {
                    join(essential, &[]).or_else(|| join(None, &optional[..optional.len().min(1)]))
                }
            })
    }

    pub(super) fn composer_place(&self, status: Option<&str>, outer: usize) -> Option<String> {
        let cells = outer.saturating_sub(6 + status.map_or(0, |label| width_of(label) + 3));
        if cells == 0 {
            return None;
        }
        let place = fg(&self.place_label(cells), &self.palette.muted);
        let count = self
            .snapshot
            .as_ref()
            .map_or(0, |view| view.unread_lines.len());
        if count == 0 {
            return Some(place);
        }
        let full = format!("{} ({count}) · /lines", t("Unread"));
        let compact = format!("/lines ({count})");
        let Some(label) = [full.as_str(), compact.as_str(), "/lines", "*"]
            .into_iter()
            .find(|label| width_of(label) <= cells)
        else {
            return Some(place);
        };
        let width = width_of(label);
        let label = fg(label, &self.palette.highlight);
        if width + 2 + width_of(&place) <= cells && width_of(&place) != 0 {
            Some(format!("{label}  {place}"))
        } else {
            Some(label)
        }
    }

    pub(super) fn status_line(&self, cols: usize) -> String {
        use dim_agent_types::PermissionPreset;
        let p = &self.palette;
        let permission = match &self.permission_policy {
            Some(policy) => {
                let color = match policy.preset {
                    PermissionPreset::ReadOnly => &p.permission_read,
                    PermissionPreset::WorkspaceWrite | PermissionPreset::AutoReview => {
                        &p.permission_write
                    }
                    PermissionPreset::FullAccess => &p.permission_full,
                };
                let base = fg(&format!("⏵⏵ {}", preset_label(policy.preset)), color);
                match self.command_boundary.warning(policy.preset) {
                    Some(warning) => {
                        format!("{base} {} {}", fg("·", &p.muted), fg(warning, &p.warning))
                    }
                    None => base,
                }
            }
            None => fg(&format!("⏵⏵ {}", t("Permission unavailable")), &p.muted),
        };
        let env_suffix = match &self.session_envs {
            Some(envs) if !envs.is_local_only() => envs.active().map(|active| {
                let extra = if envs.envs.len() > 1 {
                    format!(" (+{})", envs.envs.len() - 1)
                } else {
                    String::new()
                };
                if active.online {
                    format!(
                        " {} {}",
                        fg("·", &p.muted),
                        fg(&format!("● {}{extra}", active.target), &p.highlight)
                    )
                } else {
                    format!(
                        " {} {}",
                        fg("·", &p.muted),
                        fg(&format!("○ {} (offline){extra}", active.target), &p.warning)
                    )
                }
            }),
            _ => None,
        };
        let total = cols.saturating_sub(2);
        let prefix = match env_suffix {
            Some(env) => format!("{}{permission}{env}", " ".repeat(MARGIN)),
            None => format!("{}{permission}", " ".repeat(MARGIN)),
        };
        clip(&prefix, total).0
    }

    pub(super) fn replaced_notice(&self, cols: usize) -> Vec<String> {
        if self.notice.is_none() && self.failure.is_none() && !self.reconnecting {
            return Vec::new();
        }
        let Some(text) = self.slot() else {
            return Vec::new();
        };
        let color = if self.notice.is_some() {
            &self.palette.highlight
        } else {
            &self.palette.muted
        };
        let width = cols.saturating_sub(MARGIN + 1).max(1);
        wrap_words(&text, width)
            .into_iter()
            .map(|row| format!("{}{}", " ".repeat(MARGIN), fg(&row, color)))
            .collect()
    }
}

pub(super) fn format_elapsed(elapsed: Duration) -> String {
    let ms = elapsed.as_millis();
    if ms < 1000 {
        return "<1s".to_owned();
    }
    if ms < 60_000 {
        return format!("{}s", ms / 1000);
    }
    format!("{}m{:02}s", ms / 60_000, (ms % 60_000) / 1000)
}

pub(super) const QUEUE_MAX_ROWS: usize = 5;

pub(super) const QUEUE_HINT: &str =
    "/queue · Shift+← edit last · empty: {key} steer · Ctrl+Enter send now";
pub(super) const QUEUE_HINT_MORE: &str = "+{count} more · {hint}";

pub(super) fn queue_strip(
    items: &[(String, String)],
    height: usize,
    cols: usize,
    p: &Palette,
    hint: &str,
) -> Vec<String> {
    use crate::ui::render::panel::bordered;
    use crate::ui::text::truncate_cells;
    let outer = cols.saturating_sub(2 + MARGIN).max(4);
    let inner = outer.saturating_sub(4).max(1);
    let shown = &items[..items.len().min(height)];
    let hidden = items.len() - shown.len();
    let mut rows: Vec<String> = shown
        .iter()
        .map(|(_, text)| {
            let preview = text.split_whitespace().collect::<Vec<_>>().join(" ");
            fg(&truncate_cells(&format!("› {preview}"), inner), &p.accent)
        })
        .collect();
    rows.resize_with(height, String::new);
    let more;
    let hint = if hidden > 0 {
        more = tf(
            QUEUE_HINT_MORE,
            &[("count", &hidden.to_string()), ("hint", hint)],
        );
        &more
    } else {
        hint
    };
    rows.push(fg(&truncate_cells(hint, inner), &p.muted));
    let title = paint(
        &tf("Queue ({count})", &[("count", &items.len().to_string())]),
        Paint {
            fg: Some(&p.accent),
            bold: true,
            ..Paint::default()
        },
    );
    let margin = " ".repeat(MARGIN);
    bordered(&rows, outer, None, &p.border, Some(&title), None)
        .into_iter()
        .map(|row| format!("{margin}{row}"))
        .collect()
}

pub(super) type SideThinking = (Detail, String, String);

pub(super) fn side_reply(
    side: &SideLine,
    (cols, height): (usize, usize),
    detail: Detail,
    issuer: Option<&str>,
    thinking: &dyn Fn(&ViewRow) -> Option<SideThinking>,
    p: &Palette,
    markdown: &MarkdownRenderer,
) -> Frame {
    let inner = cols
        .saturating_sub(2 + MARGIN)
        .max(4)
        .saturating_sub(4)
        .max(1);
    let mut blocks = Vec::new();
    let mut rows = 0;
    for (index, row) in side.rows.iter().enumerate().rev() {
        if rows >= height {
            break;
        }
        if row.kind == RowKind::UserMessage
            || row.kind == RowKind::ToolCall && !opens_group(&side.rows, index)
        {
            continue;
        }
        let mut key = None;
        let block = match row.kind {
            RowKind::StreamingAssistant => Block::Assistant(row.text.clone()),
            RowKind::Thinking => {
                let Some((detail, excerpt, identity)) = thinking(row) else {
                    continue;
                };
                key = Some(identity);
                Block::Thinking {
                    source_id: row.row_id.clone(),
                    text: if detail == Detail::Expanded {
                        row.text.clone()
                    } else {
                        String::new()
                    },
                    excerpt,
                    elapsed_ms: row.elapsed_ms,
                    expanded: detail == Detail::Expanded,
                    streamed: false,
                }
            }
            _ => project_row(&side.rows, index, detail, issuer),
        };
        let rendered = render_block(&block, inner, p, markdown, false);
        rows += rendered.len() + 1;
        blocks.push((rendered, key));
    }
    blocks.reverse();
    let mut frame = Frame::default();
    for (block, key) in blocks {
        if !frame.live.is_empty() {
            frame.live.push(String::new());
        }
        if let Some(key) = key {
            frame.thought_rows.extend(
                (0..block.len())
                    .map(|row| (frame.live.len() + row, 0..inner, key.clone(), row != 0)),
            );
        }
        frame.live.extend(block);
    }
    frame
}

pub(super) fn side_panel(
    side: &SideLine,
    reply: Frame,
    height: usize,
    cols: usize,
    p: &Palette,
) -> Frame {
    use crate::ui::render::panel::bordered;
    let outer = cols.saturating_sub(2 + MARGIN).max(4);
    let inner = outer.saturating_sub(4).max(1);
    let skip = reply.live.len().saturating_sub(height);
    let mut rows: Vec<String> = reply.live[skip..].to_vec();
    rows.resize_with(height, String::new);
    let state = match side.state {
        LineState::Working => format!("{}…", t("working")),
        LineState::Waiting => t("done").to_owned(),
        _ => crate::ui::lines_panel::state_label(&side.state),
    };
    rows.push(fg(&truncate_cells(&format!("⑂ {state}"), inner), &p.muted));
    let header = match side.label() {
        Some(label) => format!(
            "⑂ {} · {}",
            crate::sanitize::safe(label),
            short_id(&side.id)
        ),
        None => format!("⑂ {}", short_id(&side.id)),
    };
    let title = paint(
        &truncate_cells(&header, inner.saturating_sub(4)),
        Paint {
            fg: Some(&p.accent),
            bold: true,
            ..Paint::default()
        },
    );
    let hint = fg(t("Esc close"), &p.muted);
    Frame {
        live: bordered(&rows, outer, None, &p.border, Some(&title), Some(&hint)),
        thought_rows: reply
            .thought_rows
            .into_iter()
            .filter_map(|(row, _, key, body)| {
                row.checked_sub(skip)
                    .filter(|row| *row < height)
                    .map(|row| (row + 1, 2..2 + inner, key, body))
            })
            .collect(),
        ..Frame::default()
    }
}

pub(super) fn chunk(lines: &[String]) -> String {
    let mut rows = vec![String::new()];
    rows.extend(lines.iter().cloned());
    pad_block(&rows)
}

pub(super) fn pad_block(rows: &[String]) -> String {
    let pad = " ".repeat(MARGIN);
    rows.iter()
        .map(|row| {
            if row.is_empty() {
                String::new()
            } else {
                format!("{pad}{row}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

pub(super) fn fullscreen_home(cols: usize, p: &Palette) -> Vec<String> {
    let cols = cols.saturating_sub(1).min(72);
    let inner = cols.saturating_sub(6 + MARGIN);
    if inner < 13 {
        return vec![fg("DIM", &p.accent)];
    }
    let logo = inner >= 56;
    let text_width = if logo {
        inner - STARTUP_LOGO_WIDTH - STARTUP_LOGO_GAP
    } else {
        inner
    };
    let heading = tf(
        "Welcome to DIM {version}!",
        &[("version", env!("CARGO_PKG_VERSION"))],
    );
    let heading = if width_of(&heading) <= text_width {
        heading
    } else {
        "DIM".to_owned()
    };
    let mut rows = vec![
        paint(
            &heading,
            Paint {
                fg: Some(&p.text),
                bold: true,
                ..Paint::default()
            },
        ),
        String::new(),
    ];
    rows.extend(
        [
            (t("Commands"), "Ctrl+P"),
            (t("Sessions"), "/resume"),
            (t("Models"), "/models"),
            (t("scrollback"), "/tui"),
            (t("Exit"), "/exit"),
        ]
        .into_iter()
        .map(|(label, key)| {
            let (label, cells) = clip(label, text_width - key.len() - 1);
            format!(
                "{}{:padding$}{}",
                fg(&label, &p.text_soft),
                "",
                fg(key, &p.keybind),
                padding = text_width - cells - key.len()
            )
        }),
    );
    if logo {
        for (row, mark) in rows
            .iter_mut()
            .zip(STARTUP_LOGO.into_iter().chain(std::iter::repeat("")))
        {
            let gap = " ".repeat(STARTUP_LOGO_WIDTH + STARTUP_LOGO_GAP - width_of(mark));
            *row = format!("{}{gap}{row}", fg(mark, &p.accent));
        }
    }
    boxed(
        &rows,
        cols,
        &|edge| fg(edge, &p.border),
        &|_, body| body.to_owned(),
        None,
    )
}

pub(super) fn banner(cols: usize, p: &Palette, cwd: &str, branch: &str, version: &str) -> String {
    let body_width = cols.saturating_sub(2 + MARGIN).max(4) - 4;
    let greeting = [
        tf("Welcome to DIM {version}!", &[("version", version)]),
        t("Type / for commands · Ctrl+P for the palette").to_owned(),
    ];
    let header = startup_header(&greeting, body_width);
    let mut info = vec![String::new()];
    info.extend(labeled_rows(
        &[(t("Workspace"), cwd), (t("Git branch"), branch)],
        body_width,
    ));
    let rows: Vec<String> = header.iter().chain(info.iter()).cloned().collect();
    let header_rows = header.len();
    let mut text = boxed(
        &rows,
        cols,
        &|edge| fg(edge, &p.accent),
        &|index, body| {
            let color = if index < header_rows {
                &p.accent
            } else {
                &p.text_soft
            };
            fg(body, color)
        },
        None,
    )
    .join("\n");
    text.push('\n');
    text
}

pub(super) fn web_panel(cols: usize, p: &Palette, opened: &WebOpened) -> String {
    let body_width = cols.saturating_sub(2 + MARGIN).max(4) - 4;
    let greeting = [
        t("DIM Web is ready").to_owned(),
        if opened.sign_in.is_some() {
            t("Open the sign-in link below").to_owned()
        } else {
            t("Opened in your browser").to_owned()
        },
    ];
    let header = startup_header(&greeting, body_width);
    let resume = opened.session_id.map(|id| format!("dimcode --resume {id}"));
    let mut pairs = vec![(t("Web"), opened.url)];
    if let Some(resume) = &resume {
        pairs.push((t("Resume"), resume.as_str()));
    }
    let mut info = vec![String::new()];
    info.extend(labeled_rows(&pairs, body_width));
    info.extend([
        String::new(),
        t("Press Ctrl+C to stop the Web workspace.").to_owned(),
    ]);
    let rows: Vec<String> = header.iter().chain(info.iter()).cloned().collect();
    let header_rows = header.len();
    let last = rows.len() - 1;
    let mut text = boxed(
        &rows,
        cols,
        &|edge| fg(edge, &p.accent),
        &|index, body| {
            let color = if index < header_rows {
                &p.accent
            } else if index == last {
                &p.muted
            } else {
                &p.text_soft
            };
            fg(body, color)
        },
        None,
    )
    .join("\n");
    text.push('\n');
    text
}

pub(super) fn labeled_rows(pairs: &[(&str, &str)], body_width: usize) -> Vec<String> {
    let inline = body_width >= 32;
    let widest = pairs
        .iter()
        .map(|(label, _)| width_of(label))
        .max()
        .unwrap_or(0);
    let label_width = if inline {
        (widest + 2).clamp(8, body_width.saturating_sub(12).max(8))
    } else {
        body_width
    };
    let value_width = body_width.saturating_sub(label_width).max(1);
    let mut rows = Vec::new();
    for (label, value) in pairs {
        if !inline {
            rows.push((*label).to_owned());
            rows.extend(wrap(value, body_width));
            continue;
        }
        for (index, part) in wrap(value, value_width).into_iter().enumerate() {
            let lead = if index == 0 { *label } else { "" };
            let pad = " ".repeat(label_width.saturating_sub(width_of(lead)));
            rows.push(format!("{lead}{pad}{part}"));
        }
    }
    rows
}

pub(super) fn whole_workspace(workspace: &str, branch: Option<&str>) -> String {
    match branch {
        Some(branch) => format!("{workspace} ({branch})"),
        None => workspace.to_owned(),
    }
}

pub(super) const MIN_PATH_TAIL_COLS: usize = 8;

pub(super) fn workspace_label(workspace: &str, branch: Option<&str>, cells: usize) -> String {
    let whole = whole_workspace(workspace, branch);
    if width_of(&whole) <= cells {
        return whole;
    }
    if let Some(branch) = branch {
        let suffix = format!(" ({branch})");
        let tail = truncate_cells_start(workspace, cells.saturating_sub(width_of(&suffix)));
        if width_of(&tail) >= MIN_PATH_TAIL_COLS {
            return format!("{tail}{suffix}");
        }
    }
    if width_of(workspace) <= cells {
        return workspace.to_owned();
    }
    truncate_cells_start(workspace, cells)
}

pub(super) fn line_path(lines: &[LineView], line: &str) -> String {
    let mut path = vec![line_name(lines, line)];
    let mut at = lines.iter().find(|view| view.id == line);
    let cut = at.and_then(|view| view.cut);
    while let Some(parent) = at.and_then(|view| view.parent.as_deref()) {
        path.push(line_name(lines, parent));
        at = lines.iter().find(|view| view.id == parent);
    }
    path.reverse();
    let path = path.join(" ▸ ");
    match cut {
        Some(cut) => format!(
            "{path} · {}",
            tf(
                "after message {count}",
                &[("count", &cut.messages.to_string())]
            )
        ),
        None => path,
    }
}

pub(super) fn line_name(lines: &[LineView], line: &str) -> String {
    const NAME_COLUMNS: usize = 24;
    match lines
        .iter()
        .find(|view| view.id == line)
        .and_then(LineView::label)
    {
        Some(label) => truncate_cells(&crate::sanitize::safe(label), NAME_COLUMNS),
        None => short_id(line).to_owned(),
    }
}

pub(super) fn git_head(cwd: &str) -> Option<PathBuf> {
    let output = std::process::Command::new("git")
        .current_dir(cwd)
        .args(["rev-parse", "--git-path", "HEAD"])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let path = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!path.is_empty()).then(|| std::path::Path::new(cwd).join(path))
}

pub(super) fn git_branch(head: &std::path::Path) -> Option<String> {
    let head = std::fs::read_to_string(head).ok()?;
    let head = head.trim();
    if head.is_empty() {
        return None;
    }
    Some(
        head.strip_prefix("ref: refs/heads/")
            .unwrap_or("HEAD")
            .to_owned(),
    )
}

pub(super) fn goodbye_panel(resume: Option<&str>) -> Vec<String> {
    let margin = " ".repeat(MARGIN);
    let mut body = vec![
        t("Bye!").to_owned(),
        String::new(),
        t("Feedback or ideas? Join us on Discord:").to_owned(),
        "https://discord.gg/ds35K3TadP".to_owned(),
    ];
    if let Some(session_id) = resume {
        body.extend([
            String::new(),
            t("To resume this session:").to_owned(),
            format!("  dimcode --resume {session_id}"),
        ]);
    }
    let inner = body.iter().map(|line| width_of(line)).max().unwrap_or(0) + 2;
    std::iter::once(format!("{margin}╭{}╮", "─".repeat(inner)))
        .chain(body.iter().map(|line| {
            format!(
                "{margin}│ {line}{} │",
                " ".repeat(inner - 2 - width_of(line))
            )
        }))
        .chain(std::iter::once(format!("{margin}╰{}╯", "─".repeat(inner))))
        .collect()
}

pub(super) fn raw_rows(text: &str) -> impl Iterator<Item = String> + '_ {
    text.trim_suffix('\n').split('\n').map(str::to_owned)
}

pub(super) type Painter<'a> = &'a dyn Fn(&str) -> String;

pub(super) fn boxed(
    rows: &[String],
    cols: usize,
    edge: Painter,
    interior: &dyn Fn(usize, &str) -> String,
    status: Option<(&str, Painter)>,
) -> Vec<String> {
    let outer = cols.saturating_sub(2 + MARGIN).max(4);
    let inner = outer - 4;
    let margin = " ".repeat(MARGIN);
    let mut out = Vec::with_capacity(rows.len() + 2);
    let status = status.map(|(text, label)| label(&clip(text, outer.saturating_sub(6)).0));
    out.push(format!(
        "{margin}{}",
        border_line(("╭", "╮"), status.as_deref(), None, outer, edge)
    ));
    for (index, row) in rows.iter().enumerate() {
        let (text, width) = clip(row, inner);
        let body = format!(" {text}{} ", " ".repeat(inner.saturating_sub(width)));
        out.push(format!(
            "{margin}{}{}{}",
            edge("│"),
            interior(index, &body),
            edge("│")
        ));
    }
    out.push(format!(
        "{margin}{}",
        edge(&format!("╰{}╯", "─".repeat(outer - 2)))
    ));
    out
}

pub(super) fn border_line(
    corners: (&str, &str),
    left: Option<&str>,
    right: Option<&str>,
    outer: usize,
    edge: Painter,
) -> String {
    let room = outer.saturating_sub(2);
    let left = left.map(|label| (label, width_of(label) + 3));
    let mut right = right.map(|label| (label, width_of(label) + 3));
    let used = |l: Option<(&str, usize)>, r: Option<(&str, usize)>| {
        l.map_or(0, |l| l.1) + r.map_or(0, |r| r.1)
    };
    if used(left, right) >= room {
        right = None;
    }
    let left = left.filter(|l| l.1 < room);
    let fill = room - used(left, right);
    let mut line = edge(corners.0);
    if let Some((label, _)) = left {
        line.push_str(&edge("─ "));
        line.push_str(label);
        line.push_str(&edge(" "));
    }
    line.push_str(&edge(&"─".repeat(fill)));
    if let Some((label, _)) = right {
        line.push_str(&edge(" "));
        line.push_str(label);
        line.push_str(&edge(" ─"));
    }
    line.push_str(&edge(corners.1));
    line
}

pub(super) const STARTUP_LOGO: [&str; 5] = [
    "██████╗ ██╗███╗   ███╗",
    "██╔══██╗██║████╗ ████║",
    "██║  ██║██║██╔████╔██║",
    "██████╔╝██║██║╚██╔╝██║",
    "╚═════╝ ╚═╝╚═╝ ╚═╝ ╚═╝",
];
pub(super) const STARTUP_LOGO_WIDTH: usize = 22;
pub(super) const STARTUP_LOGO_GAP: usize = 2;

pub(super) fn startup_header(greeting: &[String], body_width: usize) -> Vec<String> {
    if body_width < STARTUP_LOGO_WIDTH {
        return greeting
            .iter()
            .flat_map(|line| wrap_words(line, body_width))
            .collect();
    }
    let text_width = body_width.saturating_sub(STARTUP_LOGO_WIDTH + STARTUP_LOGO_GAP);
    if text_width < 16 {
        return STARTUP_LOGO
            .iter()
            .map(|l| l.trim_end().to_owned())
            .chain(
                greeting
                    .iter()
                    .flat_map(|line| wrap_words(line, body_width)),
            )
            .collect();
    }
    let text: Vec<String> = greeting
        .iter()
        .flat_map(|line| wrap_words(line, text_width))
        .collect();
    let top = STARTUP_LOGO.len().saturating_sub(text.len()) / 2;
    let height = STARTUP_LOGO.len().max(top + text.len());
    (0..height)
        .map(|index| {
            let logo = STARTUP_LOGO.get(index).copied().unwrap_or("");
            let text = index
                .checked_sub(top)
                .and_then(|i| text.get(i))
                .map_or("", String::as_str);
            format!(
                "{logo:<width$}{text}",
                width = STARTUP_LOGO_WIDTH + STARTUP_LOGO_GAP
            )
            .trim_end()
            .to_owned()
        })
        .collect()
}

pub(super) fn saved_detail(home: &std::path::Path, key: &str) -> Detail {
    match crate::ui::config::read(home, key).and_then(|v| v.as_bool()) {
        Some(true) => Detail::Expanded,
        _ => Detail::Collapsed,
    }
}

pub(super) fn saved_tool_detail(home: &std::path::Path) -> Detail {
    match crate::ui::config::read(home, TOOL_DETAILS_KEY)
        .as_ref()
        .and_then(|v| v.as_str())
    {
        Some("collapsed") => Detail::Collapsed,
        Some("summary") => Detail::Summary,
        Some("expanded") => Detail::Expanded,
        _ => saved_detail(home, LEGACY_TOOL_DETAILS_KEY),
    }
}

pub(super) fn termux_height_only(previous_columns: u16, size: (u16, u16), termux: bool) -> bool {
    termux && size.0 == previous_columns
}

pub(super) fn next_tool_mode(mode: &str) -> &'static str {
    match mode {
        "normal" => "codemode",
        "codemode" => "shell",
        _ => "normal",
    }
}

pub(super) fn tool_mode_row(chosen: &str, effective: Option<&str>, available: &[String]) -> String {
    let unavailable =
        !available.is_empty() && !available.iter().any(|mode| mode.as_str() == chosen);
    let chosen = tool_mode_label(chosen);
    let effective = effective.map(tool_mode_label);
    let fallback = effective.filter(|effective| effective != &chosen);
    match (unavailable, fallback) {
        (true, Some(effective)) => format!("{chosen} (unavailable) → {effective}"),
        (true, None) => format!("{chosen} (unavailable)"),
        (false, Some(effective)) => format!("{chosen} → {effective}"),
        (false, None) => chosen,
    }
}

pub(super) fn tool_mode_label(mode: &str) -> String {
    t(match mode {
        "codemode" => "Code Mode",
        "shell" => "Shell",
        _ => "Normal",
    })
    .to_owned()
}
