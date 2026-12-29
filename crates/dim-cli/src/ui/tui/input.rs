use super::*;

impl App {
    pub(super) fn handle_input(&mut self, event: InputEvent) -> Outcome {
        let key = match event {
            InputEvent::Submit => return self.submit_initial(),
            InputEvent::Paste(text) => {
                if self.command_entry_open() {
                    self.paste(text);
                    return Outcome::Continue;
                }
                match &mut self.prompt {
                    None => self.paste(text),
                    Some(Prompt::Providers(panel)) => panel.paste(&text),
                    Some(Prompt::Login(view)) => view.paste(&text),
                    Some(Prompt::Devices(panel)) => panel.paste(&text),
                    Some(Prompt::Sessions(panel)) => panel.paste(&text),
                    Some(Prompt::Tasks(panel)) => panel.paste(&text),
                    Some(Prompt::Lines(panel)) => panel.paste(&text),
                    Some(Prompt::Models(panel)) => {
                        let effect = panel.paste(&text);
                        self.apply_effect(effect);
                    }
                    Some(Prompt::Theme(panel)) => panel.paste(&text),
                    Some(Prompt::Language(panel)) => panel.paste(&text),
                    Some(Prompt::Env(panel)) => panel.paste(&text),
                    Some(Prompt::RemoteAccess(panel)) => panel.paste(&text),
                    Some(Prompt::Settings(panel)) => panel.paste(&text),
                    Some(Prompt::AutoReview(panel)) => panel.paste(&text),
                    Some(Prompt::Management(panel)) => panel.paste(&text),
                    Some(Prompt::Ask(prompt)) => prompt.paste(&text),
                    Some(_) => {}
                }
                return Outcome::Continue;
            }
            InputEvent::Key(key) => key,
            InputEvent::Mouse(_) => return Outcome::Continue,
            InputEvent::Clipboard(reply) => {
                use crate::media::clipboard::terminal::Step;
                let Some(ClipboardRead::Terminal(read)) = &mut self.clipboard else {
                    return Outcome::Continue;
                };
                match read.feed(reply, Instant::now()) {
                    Step::Pending => {}
                    Step::Send(request) => self
                        .terminal_requests
                        .push(TerminalRequest::ReadClipboard(request)),
                    Step::Done(source) => {
                        self.clipboard = None;
                        self.paste_clipboard(source);
                    }
                }
                return Outcome::Continue;
            }
        };
        let ctrl = key.mods.contains(Modifiers::CTRL);
        if let Some(Prompt::Report(report)) = &mut self.prompt {
            let panel = report.id;
            let action = match report.key(key, std::path::Path::new(&self.cwd_key)) {
                report_panel::Input::None => None,
                report_panel::Input::Send(action) => Some(action),
                report_panel::Input::Close => {
                    if let Some(path) = report.saved_path() {
                        self.notices.push(format!(
                            "{} {}",
                            t("Saved ZIP"),
                            crate::sanitize::safe_line(&path.display().to_string())
                        ));
                    }
                    let draft = report.draft.take();
                    self.prompt = None;
                    draft.map(|draft| crate::projection::report::Action::Cancel {
                        draft,
                        generation: false,
                    })
                }
            };
            if let Some(action) = action {
                self.host
                    .send(Command::Report(crate::projection::report::Request {
                        panel,
                        action,
                    }));
            }
            return Outcome::Continue;
        }
        if let Some(Prompt::Devices(panel)) = &mut self.prompt {
            if ctrl && self.failure.is_some() && matches!(key.code, KeyCode::Char('c' | 'd')) {
                return Outcome::Exit(0);
            }
            if ctrl && key.code == KeyCode::Char('c') {
                return self.ctrl_c();
            }
            if matches!(panel.key(key), Effect::Close) {
                self.prompt = None;
                self.sync_prompt();
            }
            return Outcome::Continue;
        }
        if self.reconnecting {
            let command = (key.code == KeyCode::Enter && self.composer.command_entry())
                .then(|| self.composer.text().trim());
            if (ctrl && matches!(key.code, KeyCode::Char('c' | 'd'))) || command == Some("/exit") {
                return Outcome::Exit(130);
            }
            if key.code == KeyCode::Enter {
                self.set_notice(t("Reconnecting to App Server… draft kept"));
            } else if key.code == KeyCode::Esc {
                self.prompt = None;
            } else if self.prompt.is_none() {
                if self.line_title_focused() {
                    if key.code == KeyCode::Tab && key.mods == Modifiers::NONE {
                        self.line_title.toggle();
                    } else if !(ctrl && key.code == KeyCode::Char('v')) {
                        self.line_title.handle_key(key);
                    }
                } else if self.line_title_visible()
                    && !self.composer.palette_open()
                    && !self.composer.mention_open()
                    && key.code == KeyCode::Tab
                    && key.mods == Modifiers::NONE
                {
                    self.line_title.toggle();
                } else {
                    self.composer
                        .handle_key_with_triggers(key, self.line_draft.is_none());
                    self.sync_line_title();
                }
            }
            return Outcome::Continue;
        }
        if self.failure.is_some() {
            let command = (key.code == KeyCode::Enter && self.composer.command_entry())
                .then(|| self.composer.text().trim());
            if command == Some("/devices") {
                self.composer.clear();
                self.open_devices(false);
                return Outcome::Continue;
            }
            if (ctrl && matches!(key.code, KeyCode::Char('c' | 'd'))) || command == Some("/exit") {
                return Outcome::Exit(0);
            }
            if key.code == KeyCode::Enter {
                self.set_notice(if self.failure_resumable {
                    t(if !self.failure_at_startup {
                        "Disconnected; draft kept. Exit and resume this Session."
                    } else if self.resume_target().is_some() {
                        "Could not open this Session; draft kept. Exit and resume this Session."
                    } else {
                        "Could not open this Session; draft kept. Exit and start again."
                    })
                } else {
                    t("Cannot open this Session; draft kept.")
                });
            } else if key.code == KeyCode::Esc {
                self.prompt = None;
            } else if self.prompt.is_none() {
                self.composer.handle_key(key);
            }
            return Outcome::Continue;
        }
        if ctrl && key.code == KeyCode::Char('c') {
            return self.ctrl_c();
        }
        if self.decision_allows_commands() {
            if self.command_entry_open() {
                if ctrl && key.code == KeyCode::Char('o') {
                    return Outcome::Continue;
                }
                if key.code == KeyCode::Esc
                    && !self.composer.palette_open()
                    && !self.composer.mention_open()
                {
                    self.composer.clear();
                    self.line_title.clear();
                    return Outcome::Continue;
                }
                return self.composer_key(key);
            }
            if (key.code == KeyCode::Char('/') && key.mods.0 & !Modifiers::SHIFT.0 == 0)
                || (ctrl && key.code == KeyCode::Char('p'))
            {
                self.open_palette();
                return Outcome::Continue;
            }
        }
        if ctrl
            && key.code == KeyCode::Char('o')
            && !self.composer.palette_open()
            && !self.composer.mention_open()
            && !self.composer.command_entry()
            && (self.prompt.is_none() || self.decision_allows_commands())
        {
            self.toggle_all_details();
            return Outcome::Continue;
        }
        if let Some(prompt) = &mut self.prompt {
            let effect = match prompt {
                Prompt::Devices(p) => p.key(key),
                Prompt::Sessions(p) => p.handle_key(key),
                Prompt::Tasks(p) => p.handle_key(key),
                Prompt::Lines(p) => p.handle_key(key),
                Prompt::Timeline(p) => p.handle_key(key),
                Prompt::Queue(p) => p.handle_key(key),
                Prompt::Export(p) => match p.handle_key(key) {
                    ListEvent::Pick { id: format, .. } => Effect::Export(if format == "markdown" {
                        crate::commands::export::Format::Markdown
                    } else {
                        crate::commands::export::Format::Json
                    }),
                    ListEvent::Close => Effect::Close,
                    ListEvent::None | ListEvent::Refresh => Effect::None,
                },
                Prompt::Fork(p) => p.handle_key(key),
                Prompt::Report(_) => unreachable!("report handles its own input"),
                Prompt::Models(p) => p.handle_key(key),
                Prompt::Providers(p) => p.handle_key(key),
                Prompt::Plugins(p) => p.handle_key(key),
                Prompt::Runtime(p) => p.handle_key(key),
                Prompt::Management(p) => p.handle_key(key),
                Prompt::Login(p) => match p.handle_key(key) {
                    Effect::OauthBack => Effect::Close,
                    Effect::OauthCancel => {
                        self.host.send(Command::OauthCancel);
                        Effect::Close
                    }
                    other => other,
                },
                Prompt::Approvals(p) => p.handle_key(key),
                Prompt::Theme(p) => p.handle_key(key),
                Prompt::Language(p) => p.handle_key(key),
                Prompt::Env(p) => p.handle_key(key),
                Prompt::RemoteAccess(p) => p.handle_key(key),
                Prompt::Settings(p) => p.handle_key(key),
                Prompt::AutoReview(p) => p.handle_key(key),
                Prompt::Exit(p) => p.handle_key(key),
                Prompt::Upgrade(p) => p.handle_key(key),
                Prompt::Permission(p) => p.handle_key(key),
                Prompt::Ask(p) => p.handle_key(key),
                Prompt::Effort(p) => p.handle_key(key),
            };
            let outcome = self.apply_effect(effect);
            self.sync_task_details();
            if matches!(self.prompt, Some(Prompt::Sessions(_))) {
                self.sync_sessions();
            }
            return outcome;
        }
        self.composer_key(key)
    }

    pub(super) fn composer_key(&mut self, key: KeyEvent) -> Outcome {
        let ctrl = key.mods.contains(Modifiers::CTRL);
        let picker = self.composer.palette_open() || self.composer.mention_open();
        if self.line_title_focused() {
            match key.code {
                KeyCode::Esc => {
                    self.cancel_line_entry();
                }
                KeyCode::Tab if key.mods == Modifiers::NONE => {
                    self.line_title.toggle();
                }
                KeyCode::Char('v') if ctrl => {}
                KeyCode::Enter
                    if key.mods.contains(Modifiers::SHIFT) || key.mods.contains(Modifiers::ALT) =>
                {
                    self.set_notice(t("Line title must be a single line"));
                }
                KeyCode::Char('j') if ctrl && key.mods == Modifiers::CTRL => {
                    self.set_notice(t("Line title must be a single line"));
                }
                KeyCode::Enter => {
                    if self.send_now.is_some() {
                        self.set_notice(t(
                            "Send now is still stopping the run; the draft was kept",
                        ));
                        return Outcome::Continue;
                    }
                    if self.insertion_pending() {
                        self.refuse_while_inserting();
                        return Outcome::Continue;
                    }
                    let title = match self.validated_line_title() {
                        Ok(title) => title,
                        Err(reason) => {
                            self.set_notice(reason);
                            return Outcome::Continue;
                        }
                    };
                    let outcome = self.composer.submit();
                    if matches!(
                        outcome,
                        ComposerOutcome::Handled | ComposerOutcome::Rejected(_)
                    ) {
                        self.focus_line_task();
                    }
                    let result = self.finish_composer(outcome, SubmitMode::Queue, title);
                    self.sync_line_title();
                    return result;
                }
                _ => {
                    self.line_title.handle_key(key);
                }
            }
            return Outcome::Continue;
        }
        if self.line_title_visible()
            && !picker
            && key.code == KeyCode::Tab
            && key.mods == Modifiers::NONE
        {
            self.line_title.toggle();
            return Outcome::Continue;
        }
        let ctrl_enter = key.code == KeyCode::Enter && ctrl;
        if ctrl_enter && !picker && !self.opening_line() {
            if self.shell.is_some()
                && (self.composer.shell().is_some()
                    || self.composer.text().trim_start().starts_with('!'))
            {
                self.set_notice(t("A shell command is already running"));
                return Outcome::Continue;
            }
            if self.composer.is_empty() && self.queued().is_empty() {
                return Outcome::Continue;
            }
            if self.send_now.is_some() || self.running() {
                if self.insertion_pending() {
                    self.refuse_while_inserting();
                    return Outcome::Continue;
                }
                self.send_now();
                return Outcome::Continue;
            }
        }
        let key = if ctrl_enter {
            KeyEvent::new(KeyCode::Enter, Modifiers::NONE)
        } else {
            key
        };
        let (key, mode) = if self.submits_in_alternate_mode(&key) {
            (
                KeyEvent::new(KeyCode::Enter, Modifiers::NONE),
                self.default_send_mode.opposite(),
            )
        } else if self.running() {
            (key, self.default_send_mode)
        } else {
            (key, SubmitMode::Queue)
        };
        let ctrl = key.mods.contains(Modifiers::CTRL);
        if self.send_now.is_some() && self.settling_key_refused(&key) {
            self.set_notice(t("Send now is still stopping the run; the draft was kept"));
            return Outcome::Continue;
        }
        if self.suggestion.is_some()
            && self.composer.is_empty()
            && self.prompt.is_none()
            && !self.line_title_visible()
            && key.mods.0 == 0
        {
            let accept = match key.code {
                KeyCode::Right => true,
                KeyCode::Tab => {
                    !self.fullscreen
                        && !self.composer.palette_open()
                        && !self.composer.mention_open()
                }
                _ => false,
            };
            if accept {
                self.accept_suggestion();
                return Outcome::Continue;
            }
        }
        match key.code {
            KeyCode::BackTab | KeyCode::Tab
                if self.keyboard_free()
                    && (key.mods == Modifiers::SHIFT
                        || (key.code == KeyCode::BackTab && key.mods == Modifiers::NONE)) =>
            {
                self.host
                    .send(self.permission_change(crate::args::permission::PresetSelection::Next));
                return Outcome::Continue;
            }
            KeyCode::Char('o')
                if ctrl
                    && (self.composer.palette_open()
                        || self.composer.mention_open()
                        || self.composer.command_entry()) =>
            {
                return Outcome::Continue;
            }
            KeyCode::Char('p') if ctrl && !self.composer.palette_open() => {
                self.open_palette();
                return Outcome::Continue;
            }
            KeyCode::Char('d') if ctrl => {
                if self.composer.is_empty() {
                    return Outcome::Exit(0);
                }
            }
            KeyCode::Char('v') if ctrl && self.composer.shell().is_none() => {
                self.read_clipboard();
                return Outcome::Continue;
            }
            KeyCode::Enter if key.mods.0 == 0 && self.insertion_pending() => {
                if self.composer.mention_key(key).is_some() {
                    return Outcome::Continue;
                }
                self.refuse_while_inserting();
                return Outcome::Continue;
            }
            KeyCode::Char('s') if ctrl => {
                if self.insertion_pending() {
                    self.refuse_while_inserting();
                    return Outcome::Continue;
                }
                if self.default_send_mode == SubmitMode::Queue {
                    self.steer();
                }
                return Outcome::Continue;
            }
            KeyCode::Esc if !self.composer.palette_open() && !self.composer.mention_open() => {
                if self
                    .send_now
                    .as_ref()
                    .is_some_and(|pending| !pending.in_composer)
                    && self.cancel_line_entry()
                {
                } else if let Some(pending) = &mut self.send_now {
                    pending.submit_cancelled = true;
                    self.set_notice(t("Send now cancelled; the draft was kept"));
                } else if self.snapshot.as_mut().and_then(|s| s.side.take()).is_some() {
                    self.host.send(Command::CloseSide);
                } else if self.cancel_line_entry() {
                } else if self.shell.is_some() {
                    self.stop_shell();
                } else if self.running() {
                    self.recall_all_queued();
                    self.interrupt();
                } else if self.composer.shell().is_some() {
                    self.composer.clear();
                } else if self.suggestion.is_some() {
                    self.dismiss_suggestion();
                }
                return Outcome::Continue;
            }
            KeyCode::Enter
                if key.mods.0 == 0
                    && !self.opening_line()
                    && self.shell.is_some()
                    && (self.composer.shell().is_some()
                        || self.composer.text().trim_start().starts_with('!')) =>
            {
                self.set_notice(t("A shell command is already running"));
                return Outcome::Continue;
            }
            KeyCode::Enter
                if key.mods.0 == 0
                    && self.composer.is_empty()
                    && let Some(pending) = self
                        .deliveries
                        .get_mut(&self.upload_scope(&self.session_id, &self.target_line())) =>
            {
                if !pending.in_flight {
                    pending.in_flight = true;
                    self.host.send(Command::DeliverDraft {
                        draft: pending.draft.clone(),
                        reconcile: true,
                    });
                }
                return Outcome::Continue;
            }
            KeyCode::Enter
                if key.mods.0 == 0
                    && !self.opening_line()
                    && self.composer.is_empty()
                    && !self.queued().is_empty() =>
            {
                self.steer();
                return Outcome::Continue;
            }
            KeyCode::Enter
                if key.mods.0 == 0
                    && !self.opening_line()
                    && self.composer.is_empty()
                    && self.snapshot.as_ref().is_some_and(|snapshot| {
                        snapshot.tasks.iter().any(|task| task.finished.is_none())
                    }) =>
            {
                self.run_command("tasks", "");
                return Outcome::Continue;
            }
            KeyCode::Left
                if key.mods.0 == Modifiers::SHIFT.0
                    && self.composer.is_empty()
                    && !self.queued().is_empty() =>
            {
                self.recall_newest_queued();
                return Outcome::Continue;
            }
            _ => {}
        }
        if key.code == KeyCode::Char('/')
            && key.mods.0 & !Modifiers::SHIFT.0 == 0
            && self.composer.is_empty()
            && self.composer.shell().is_none()
            && !self.opening_line()
        {
            self.detach_send_now_for_overlay();
        }
        let line_title = if self.opening_line() && self.composer.submits(&key) {
            match self.validated_line_title() {
                Ok(title) => title,
                Err(reason) => {
                    self.set_notice(reason);
                    return Outcome::Continue;
                }
            }
        } else {
            None
        };
        let before = self
            .send_now
            .as_ref()
            .filter(|pending| pending.in_composer)
            .map(|_| self.composer.draft_state());
        let outcome = self
            .composer
            .handle_key_with_triggers(key, self.line_draft.is_none());
        if let Some(before) = before
            && self.composer.draft_state() != before
        {
            self.leave_send_now_composer();
        }
        let result = self.finish_composer(outcome, mode, line_title);
        self.sync_line_title();
        result
    }

    pub(super) fn finish_composer(
        &mut self,
        outcome: ComposerOutcome,
        mode: SubmitMode,
        line_title: Option<String>,
    ) -> Outcome {
        match outcome {
            ComposerOutcome::Command { name, args } => {
                let menu = self.composer.take_palette_return();
                let outcome = if name == "branch" && !args.is_empty() {
                    self.open_branch_command(&args, line_title)
                } else {
                    self.run_command(&name, &args)
                };
                if self.prompt.as_ref().is_some_and(Self::command_panel) {
                    self.palette_return = menu;
                } else if name == "update" {
                    self.pending_menu_return = menu;
                }
                outcome
            }
            outcome => {
                let target = if self.line_draft.is_some() {
                    ComposerTarget::Line(line_title)
                } else {
                    ComposerTarget::Message
                };
                self.dispatch_composer(
                    outcome,
                    mode,
                    self.target_line(),
                    self.target_session(),
                    target,
                );
                if self.suggestion.is_some() && !self.composer.is_empty() {
                    self.dismiss_suggestion();
                }
                Outcome::Continue
            }
        }
    }

    pub(super) fn restore_outcome_into(composer: &mut Composer, outcome: ComposerOutcome) {
        let content = match outcome {
            ComposerOutcome::Submit(text) => {
                vec![dim_agent_types::ContentBlock::Text { text }]
            }
            ComposerOutcome::SubmitDraft { parts, .. } => {
                composer.restore_draft(parts);
                return;
            }
            _ => return,
        };
        composer.restore(dim_agent_types::UserInput { content });
    }

    pub(super) fn restore_outcome(&mut self, outcome: ComposerOutcome) {
        Self::restore_outcome_into(&mut self.composer, outcome);
    }

    pub(super) fn retry_invocation(&self) -> String {
        retry_invocation(
            &self.invocation,
            &self.program,
            self.target
                .as_ref()
                .and_then(|target| target.address.as_deref()),
        )
    }

    pub(super) fn resume_target(&self) -> Option<&str> {
        self.failure_resume
            .as_deref()
            .filter(|id| !id.is_empty())
            .or(Some(self.session_id.as_str()).filter(|id| !id.is_empty()))
    }

    pub(super) fn dispatch_composer(
        &mut self,
        outcome: ComposerOutcome,
        mode: SubmitMode,
        line: String,
        session: Origin,
        target: ComposerTarget,
    ) -> Outcome {
        if self.attachment_submission_pending(&line)
            && matches!(
                outcome,
                ComposerOutcome::Submit(_) | ComposerOutcome::SubmitDraft { .. }
            )
        {
            self.restore_outcome(outcome);
            self.set_notice(t(
                "The previous attachment submission is pending; draft retained",
            ));
            return Outcome::Continue;
        }
        if self.send_now.is_some()
            && self.line_draft.is_none()
            && matches!(
                outcome,
                ComposerOutcome::Submit(_) | ComposerOutcome::SubmitDraft { .. }
            )
        {
            debug_assert!(
                false,
                "a send key reached the composer while a send-now was settling"
            );
            self.restore_outcome(outcome);
            self.set_notice(t("Send now is still stopping the run; the draft was kept"));
            return Outcome::Continue;
        }
        match (outcome, target) {
            (ComposerOutcome::Submit(text), ComposerTarget::Line(line_title)) => {
                self.open_line(&text, line_title);
            }
            (
                ComposerOutcome::SubmitDraft { text, parts, .. },
                ComposerTarget::Line(line_title),
            ) => {
                if parts
                    .iter()
                    .any(|part| matches!(part, DraftPart::File { .. }))
                {
                    self.composer.restore_draft(parts);
                    self.set_notice(t(
                        "A line opens from text; images and files were not included",
                    ));
                    return Outcome::Continue;
                }
                if parts.iter().any(|part| matches!(part, DraftPart::Block(_))) {
                    self.set_notice(t(
                        "A line opens from text; images and files were not included",
                    ));
                }
                self.open_line(&text, line_title);
            }
            (ComposerOutcome::Submit(text), ComposerTarget::Message) => {
                let text = text.trim().to_owned();
                history::append(&self.home, &self.history_key, &text);
                self.composer.push_history(&text);
                self.jump = Some(Jump::Bottom);
                if mode == SubmitMode::Queue && self.running() {
                    self.set_notice(t("Message queued"));
                }
                self.host.submit(text, mode, line, session);
            }
            (ComposerOutcome::SubmitDraft { text, parts, files }, ComposerTarget::Message) => {
                if self.target.as_ref().is_some_and(|t| t.address.is_some()) {
                    self.preparing_draft = Some(PreparingDraft {
                        original: parts.clone(),
                        cancel: tokio_util::sync::CancellationToken::new(),
                        session: session.clone(),
                        line: line.clone(),
                    });
                } else {
                    history::append(&self.home, &self.history_key, text.trim());
                    self.composer.push_history(text.trim());
                }
                self.jump = Some(Jump::Bottom);
                if mode == SubmitMode::Queue && self.running() {
                    self.set_notice(t("Message queued"));
                }
                let submission_id = uuid::Uuid::new_v4().to_string();
                if !files.is_empty() {
                    self.sent_files.insert(submission_id.clone(), files);
                }
                self.host.send(Command::SubmitDraft {
                    submission_id,
                    preparation: self
                        .preparing_draft
                        .as_ref()
                        .map(|pending| pending.cancel.clone()),
                    parts,
                    mode,
                    line,
                    session,
                });
            }
            (ComposerOutcome::Shell { command, shell }, _) => {
                let entry = format!("{}{command}", shell.prefix());
                history::append(&self.home, &self.history_key, &entry);
                self.composer.push_history(&entry);
                self.jump = Some(Jump::Bottom);
                let running = crate::ui::shell::Running::new(command, shell == Shell::Private);
                self.host.send(Command::ShellRun {
                    run_id: running.run_id.clone(),
                    command: running.command.clone(),
                    private: running.private,
                    line,
                    session,
                });
                self.shell = Some(running);
            }
            (ComposerOutcome::Command { name, args }, _) => return self.run_command(&name, &args),
            (ComposerOutcome::Rejected(reason), _) => self.set_notice(reason),
            (ComposerOutcome::Handled | ComposerOutcome::Pass, _) => {}
        }
        Outcome::Continue
    }

    pub(super) fn submit_initial(&mut self) -> Outcome {
        let Some(initial) = self.initial.take() else {
            return Outcome::Continue;
        };
        self.composer.set_command_draft(&initial.text);
        for image in &initial.images {
            let _ = self.composer.attach_image(image.clone());
        }
        if self.failure.is_some() || self.reconnecting {
            return Outcome::Continue;
        }
        let outcome = self.composer.submit();
        let submitted = matches!(
            outcome,
            ComposerOutcome::Submit(_) | ComposerOutcome::SubmitDraft { .. }
        ) && self.line_draft.is_none();
        if submitted && self.session_id.is_empty() {
            self.unsent = Some(initial);
        }
        let session = if self.session_id.is_empty() {
            match &self.startup_session {
                Some(session) => Origin::Session(session.clone()),
                None => Origin::Home,
            }
        } else {
            Origin::Session(self.session_id.clone())
        };
        self.dispatch_composer(
            outcome,
            SubmitMode::Queue,
            String::new(),
            session,
            ComposerTarget::Message,
        )
    }

    pub(super) fn restore_unsent(&mut self) {
        let Some(initial) = self.unsent.take() else {
            return;
        };
        if self.has_active_draft() {
            self.notices
                .push(t("The first message was not sent; your new draft was kept.").to_owned());
            return;
        }
        self.composer.set_draft(&initial.text);
        for image in initial.images {
            let _ = self.composer.attach_image(image);
        }
    }

    pub(super) fn copy_user_message(&mut self, index: usize, text: String, media: bool) {
        self.copying = None;
        self.copied = None;
        let Some(Block::User {
            text: original,
            display,
            cut,
            branch,
            ..
        }) = self.active_history().get(index)
        else {
            return;
        };
        let mut message = CopiedMessage::new(text, media);
        if let (Some(target), Some(cut)) = (&self.target, cut)
            && !self.shows_member()
            && CopiedMessage::may_have_attachments(original, display.as_deref())
        {
            let session = self.session_id.clone();
            let branch = branch.clone().unwrap_or_else(|| self.target_line());
            let sequence = cut + 1;
            let config = target.config.clone();
            let instance = target.instance.clone();
            let (mut send, receive) = tokio::sync::oneshot::channel();
            target.runtime.spawn(async move {
                tokio::select! {
                    _ = send.closed() => return,
                    _ = tokio::time::timeout(
                        Duration::from_secs(5),
                        message.load(&config, &instance, &session, &branch, sequence),
                    ) => {}
                }
                let _ = send.send(message);
            });
            self.copying = Some(receive);
        } else {
            self.finish_copy(message);
        }
    }

    pub(super) fn finish_copy(&mut self, mut message: CopiedMessage) {
        if message.revision != clipboard_revision() {
            return;
        }
        let shortened = message.prepare_text();
        if let Some(id) = &message.submission_id
            && let Some(files) = self.sent_files.get(id)
        {
            message.files.clone_from(files);
        }
        #[cfg(target_os = "macos")]
        if message.revision.is_some()
            && objc2::rc::autoreleasepool(|_| {
                message.write(&objc2_app_kit::NSPasteboard::generalPasteboard())
            })
        {
            self.copied = Some(message);
            self.set_notice(t(if shortened {
                "Copy shortened for privacy."
            } else {
                "Copied to clipboard"
            }));
            return;
        }
        self.terminal_requests.push(TerminalRequest::Copy {
            text: message.text.clone(),
            shortened,
        });
        self.copied = Some(message);
    }

    pub(super) fn paste(&mut self, text: String) {
        self.dismiss_suggestion();
        if self.line_title_focused() {
            if self.line_title.paste(&text) {
                self.set_notice(t("Line title must be a single line"));
            }
            return;
        }
        self.paste_into_composer(text);
    }

    pub(super) fn paste_into_composer(&mut self, text: String) {
        self.dismiss_suggestion();
        if let Some(message) = &self.copied {
            if message.revision != clipboard_revision()
                || message.text != text.replace("\r\n", "\n").replace('\r', "\n")
            {
                self.copied = None;
            } else if self.composer.shell().is_none()
                && !self.command_entry_open()
                && !self.composer.command_entry()
                && !self.opening_line()
                && let Some(input) = &message.input
            {
                let images = input
                    .content
                    .iter()
                    .filter(|block| matches!(block, dim_agent_types::ContentBlock::Image { .. }))
                    .count();
                if self.composer.image_count() + images > crate::media::attachments::MAX_IMAGES {
                    self.set_notice(t("A submission accepts at most 20 images"));
                    return;
                }
                self.composer.insert_message(input.clone(), &message.files);
                self.leave_send_now_composer();
                return;
            }
        }
        let base = self
            .target
            .as_ref()
            .filter(|target| target.address.is_some())
            .map_or(std::path::Path::new(&self.cwd_key), |target| {
                target.keyboard_dir()
            });
        let paths = match self.composer.shell() {
            Some(_) => None,
            None => crate::media::attachments::pasted_entries(&text, base),
        };
        match paths {
            Some(paths) => self.attach_paths(&paths),
            None => {
                let before = self
                    .send_now
                    .as_ref()
                    .filter(|pending| pending.in_composer)
                    .map(|_| self.composer.draft_state());
                self.composer.paste(&text);
                if let Some(before) = before
                    && self.composer.draft_state() != before
                {
                    self.leave_send_now_composer();
                }
            }
        }
    }

    pub(super) fn attach_paths(&mut self, paths: &[std::path::PathBuf]) {
        if self.insertion_refused() {
            return;
        }
        if self.image_read.is_some() {
            self.set_notice(t(
                "An image is still being inserted; paste again when it is in",
            ));
            return;
        }
        if self.clipboard.is_some() {
            self.set_notice(t(
                "The clipboard is still being inserted; paste again when it is in",
            ));
            return;
        }
        let plan = match self.composer.plan_files(paths) {
            Ok(plan) => plan,
            Err(error) => {
                self.set_notice(error);
                return;
            }
        };
        if plan.iter().any(|planned| planned.read) {
            let (send, receive) = std::sync::mpsc::channel();
            let reading = plan.clone();
            let started = std::thread::Builder::new()
                .name("dim-images".into())
                .spawn(move || {
                    let _ = send.send(crate::ui::composer::read_planned(&reading));
                });
            match started {
                Ok(_) => {
                    self.image_read = Some(ImageRead { plan, receive });
                    self.set_notice(t("Reading image…"));
                }
                Err(error) => self.set_notice(error.to_string()),
            }
            return;
        }
        let images = vec![None; plan.len()];
        self.composer.insert_files(plan, images);
        self.notice = None;
    }

    pub(super) fn write_terminal_requests(
        &mut self,
        mut write: impl FnMut(&[u8]) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        for request in std::mem::take(&mut self.terminal_requests) {
            match request {
                TerminalRequest::ReadClipboard(bytes) => write(&bytes)?,
                TerminalRequest::Copy { text, shortened } => {
                    let bytes =
                        crate::media::clipboard::osc52(&text, crate::ui::terminal::in_tmux());
                    self.set_notice(t(if write(&bytes).is_err() {
                        "Could not copy: clipboard unavailable."
                    } else if shortened {
                        "Copy shortened for privacy."
                    } else {
                        "Copy request sent to terminal."
                    }));
                }
            }
        }
        Ok(())
    }

    pub(super) fn read_clipboard(&mut self) {
        if self.clipboard.is_some() {
            return;
        }
        if self.insertion_refused() {
            return;
        }
        if self.image_read.is_some() {
            self.set_notice(t(
                "An image is still being inserted; paste again when it is in",
            ));
            return;
        }
        if let Some(message) = &self.copied
            && message.revision.is_some()
            && message.revision == clipboard_revision()
        {
            self.paste_into_composer(message.text.clone());
            return;
        }
        if self.terminal_clipboard {
            self.clipboard_reads += 1;
            let (read, request) = crate::media::clipboard::terminal::Read::start(
                format!("dim-{}", self.clipboard_reads),
                Instant::now(),
            );
            self.clipboard = Some(ClipboardRead::Terminal(read));
            self.terminal_requests
                .push(TerminalRequest::ReadClipboard(request));
            self.set_notice(t("Reading clipboard…"));
            return;
        }
        let (send, receive) = std::sync::mpsc::channel();
        let started = std::thread::Builder::new()
            .name("dim-clipboard".into())
            .spawn(move || {
                let read = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(Into::into)
                    .and_then(|runtime| runtime.block_on(crate::media::clipboard::read()));
                let _ = send.send(read);
            });
        match started {
            Ok(_) => {
                self.clipboard = Some(ClipboardRead::Native(receive));
                self.set_notice(t("Reading clipboard…"));
            }
            Err(error) => {
                self.set_notice(tf("Clipboard: {reason}", &[("reason", &error.to_string())]))
            }
        }
    }

    pub(super) fn paste_clipboard(
        &mut self,
        source: crate::Result<crate::media::clipboard::Source>,
    ) {
        use crate::media::clipboard::Source;
        match source {
            Ok(Source::Text(text)) => {
                self.notice = None;
                self.paste_into_composer(text);
            }
            Ok(Source::Files(paths)) => self.attach_paths(&paths),
            Ok(Source::Image(image)) => match self.composer.attach_image(image) {
                Ok(()) => self.notice = None,
                Err(reason) => self.set_notice(tf("Clipboard: {reason}", &[("reason", &reason)])),
            },
            Err(error) => {
                self.set_notice(tf("Clipboard: {reason}", &[("reason", &error.to_string())]))
            }
        }
        self.settle_pending_attachment();
    }

    pub(super) fn stop_shell(&mut self) {
        if let Some(running) = self.shell.as_mut().filter(|r| !r.stopping) {
            running.stopping = true;
            self.host.send(Command::ShellStop {
                run_id: running.run_id.clone(),
            });
        }
    }

    pub(super) fn shell_done(
        &mut self,
        running: crate::ui::shell::Running,
        result: Result<crate::model::shell::ShellResult, String>,
    ) {
        use crate::model::shell::Recorded;
        let run = running.finish(&result);
        match &result {
            Ok(reply) if !run.private => match &reply.recorded {
                Some(Recorded::Written { .. }) => return,
                Some(Recorded::Failed { error }) => self.set_notice(tf(
                    "Shell output was not recorded: {reason}",
                    &[("reason", &error.message)],
                )),
                None => {}
            },
            Ok(_) => {}
            Err(reason) => self.set_notice(tf("Shell: {reason}", &[("reason", reason)])),
        }
        self.shell_runs.push(run);
    }

    pub(super) fn ctrl_c(&mut self) -> Outcome {
        if let Some(pending) = &self.preparing_draft {
            pending.cancel.cancel();
            return Outcome::Continue;
        }
        if self.shell.is_some() && !matches!(self.prompt, Some(Prompt::Ask(_))) {
            self.stop_shell();
            return Outcome::Continue;
        }
        if self.composer.is_empty()
            && self.composer.shell().is_some()
            && !matches!(self.prompt, Some(Prompt::Ask(_)))
        {
            self.leave_send_now_composer();
            self.composer.clear();
            return Outcome::Continue;
        }
        let now = Instant::now();
        let armed = self.exit_armed_until.is_some_and(|until| now < until);
        if self.fullscreen
            && let Some(reason) = self.busy_reason()
            && self.composer.is_empty()
            && armed
        {
            self.prompt = Some(Prompt::Exit(ExitConfirm::new(reason)));
            return Outcome::Continue;
        }
        if let Some(reason) = self.busy_reason().filter(|_| !self.fullscreen) {
            if armed {
                self.prompt = Some(Prompt::Exit(ExitConfirm::new(reason)));
            } else {
                self.interrupt();
                self.arm_exit();
                self.set_notice(t("Interrupt requested; Ctrl+C again to exit"));
            }
            return Outcome::Continue;
        }
        if self.has_active_draft() {
            self.leave_send_now_composer();
            self.composer.clear();
            self.line_title.clear();
            self.line_draft = None;
            self.arm_exit();
            self.set_notice(t("Press Ctrl+C again to exit"));
            return Outcome::Continue;
        }
        if armed {
            return Outcome::Exit(130);
        }
        self.arm_exit();
        self.set_notice(t("Press Ctrl+C again to exit"));
        Outcome::Continue
    }

    pub(super) fn interrupt(&mut self) {
        if let Some(Prompt::Ask(prompt)) = &self.prompt {
            self.host.send(Command::StopQuestion {
                session_id: self.session_id.clone(),
                branch_id: prompt.call.branch_id.clone(),
                stop_turn: self.running(),
            });
        } else {
            let line = self.target_line();
            let session = self.target_session();
            self.host.stop(line, session);
        }
        self.set_notice(t("Stopping"));
    }

    pub(super) fn place_label(&self, cells: usize) -> String {
        let prefix = self
            .target
            .as_ref()
            .filter(|target| target.address.is_some())
            .map(|target| format!("{}:", target.name))
            .unwrap_or_default();
        let width = cells.saturating_sub(width_of(&prefix));
        let place = self.workspace_place(width);
        format!("{}{place}", truncate_cells(&prefix, cells))
    }
}
