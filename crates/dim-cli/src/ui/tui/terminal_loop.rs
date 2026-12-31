use super::*;

pub(super) fn run_terminal(
    host: Box<dyn SessionPort>,
    surroundings: Env,
    update: tokio::sync::oneshot::Sender<UpdateRequest>,
    devices: Devices,
    target: Arc<Target>,
) -> i32 {
    let mut terminal = match Terminal::enter() {
        Ok(terminal) => terminal,
        Err(TerminalError::NotATerminal) => {
            eprintln!("dim needs an interactive terminal; use 'dim exec' for scripts");
            return 2;
        }
        Err(error) => {
            eprintln!("Error: {error}");
            return 1;
        }
    };
    i18n::set(i18n::interface_locale(&surroundings.home));
    let synchronized = !crate::ui::terminal::in_tmux();
    let mut screen = Screen::new(terminal.size(), synchronized);
    if surroundings.fullscreen {
        if terminal.set_fullscreen(true).is_err() {
            return terminal.lost();
        }
    } else if let Some((row, column)) = terminal.cursor_position() {
        screen.set_origin(if column == 0 { row } else { row + 1 });
    }
    let background = terminal
        .background_report()
        .and_then(detect::parse_background_report);
    let env = detect::env_from_process();
    let progress = ProgressBar::from_env(&env, terminal.program_status());
    let (default_id, detected) = Theme::detect(&env, true, background.as_deref());
    let saved = crate::ui::theme_panel::saved_theme_id(&surroundings.home);
    let theme = match &saved {
        Some(id) => Theme::named(
            id,
            detected.mode,
            detected.appearance,
            background.as_deref(),
        ),
        None => detected.clone(),
    };
    let cwd_key = surroundings.workspace.clone();
    let mut app = App::at_target(
        Some(target),
        host,
        MarkdownRenderer::new(&theme),
        theme.palette.clone(),
        surroundings.home.clone(),
        cwd_key,
    );
    app.fullscreen = surroundings.fullscreen;
    app.initial = surroundings.initial;
    if let Some(drafts) = surroundings.draft {
        if surroundings.resume.is_some() {
            app.startup_draft = Some(drafts);
        } else {
            app.restore_update_drafts(drafts);
        }
    }
    app.awaiting_window = surroundings.resume.is_some();
    if surroundings.resume.is_some() {
        app.switches.begin(SwitchKind::Resumed);
    }
    app.startup_session = surroundings.resume;
    app.invocation = surroundings.invocation;
    app.program = surroundings.program;
    app.terminal_clipboard =
        terminal.clipboard_protocol() && crate::media::clipboard::terminal::native_unreachable();
    app.host.send(Command::LoginStatus(DIM_OAUTH_ID.into()));
    app.theme_context = Some(ThemeContext {
        mode: detected.mode,
        appearance: detected.appearance,
        background,
        active: saved.unwrap_or_else(|| default_id.to_owned()),
    });
    app.devices = Some(devices);
    run_loop(app, terminal, screen, progress, theme, update, synchronized)
}

pub(super) fn run_loop(
    mut app: App,
    mut terminal: Terminal,
    mut screen: Screen,
    mut progress: ProgressBar,
    theme: Theme,
    update: tokio::sync::oneshot::Sender<UpdateRequest>,
    synchronized: bool,
) -> i32 {
    let notify_terminal = crate::ui::notify::Terminal::from_env();
    let mut status = Reporter::from_env();
    let mut full = app
        .fullscreen
        .then(|| FullScreen::new(terminal.size(), synchronized));
    let mut leader_full = None;
    let program_status = terminal.program_status();
    let mut title = WindowTitle::from_env(program_status, Instant::now());
    let mut drafts = HashMap::<_, DeviceDraft>::new();
    if std::env::var_os("DIMCODE_TERMINAL_PICK").is_some()
        && app.target.as_ref().is_some_and(|t| t.address.is_some())
    {
        app.open_devices(true);
    }
    let mut dirty = true;
    let mut last_frame: Option<Instant> = None;
    let mut scroll_pending = false;
    let mut wheel_deadline = None;
    let mut resize: Option<PendingResize> = None;
    let code = loop {
        for update in app.host.drain() {
            app.apply(update);
            wheel_deadline = None;
            dirty = true;
        }
        let switch_blocked = app.switch_would_strand_drafts();
        if let Some(Prompt::Devices(panel)) = &mut app.prompt {
            dirty |= panel.poll();
            if let Some(view) = panel.take_open() {
                if switch_blocked {
                    view.host.shutdown();
                    panel.refuse(
                        t("An attachment is still being prepared; wait or cancel it before switching computers.")
                            .to_owned(),
                    );
                    dirty = true;
                    continue;
                }
                let old_target = app.target.as_ref().expect("selected target");
                let previous = (
                    old_target.id.clone(),
                    app.session_id.clone(),
                    if app.session_id.is_empty() {
                        app.cwd_key.clone()
                    } else {
                        String::new()
                    },
                );
                let key = (
                    view.target.id.clone(),
                    view.session.clone().unwrap_or_default(),
                    if view.session.is_none() {
                        view.cwd.clone()
                    } else {
                        String::new()
                    },
                );
                let wanted_line = if previous == key {
                    app.snapshot.as_ref().map(|s| s.focus.as_str())
                } else {
                    drafts.get(&key).and_then(|draft| draft.line.as_deref())
                };
                if let Some(line) = wanted_line
                    && view.snapshot().is_some_and(|shown| shown.focus != line)
                {
                    panel.focus(view, line.to_owned());
                    continue;
                }
                let local_return = if old_target.address.is_none() {
                    Some((
                        app.cwd_key.clone(),
                        (!app.session_id.is_empty()).then(|| app.session_id.clone()),
                    ))
                } else {
                    app.local_return.take()
                };
                let mut next = App::at_target(
                    Some(view.target),
                    Box::new(view.host),
                    MarkdownRenderer::new(&theme),
                    app.palette.clone(),
                    app.home.clone(),
                    view.cwd,
                );
                next.devices = app.devices.take();
                next.local_return = local_return;
                next.fullscreen = app.fullscreen;
                next.terminal_clipboard = app.terminal_clipboard;
                next.theme_context = app.theme_context.take();
                std::mem::swap(&mut next.markdown, &mut app.markdown);
                next.awaiting_window = view.session.is_some();
                if view.session.is_some() {
                    next.switches.begin(SwitchKind::Resumed);
                }
                next.startup_session = view.session;
                next.invocation = app.invocation.clone();
                next.program = app.program.clone();
                for update in view.updates {
                    next.apply(update);
                }
                let mut old = std::mem::replace(&mut app, next);
                if let Some(saved) = old.save_device_draft() {
                    drafts.insert(previous, saved);
                }
                if let Some(saved) = drafts.remove(&key) {
                    app.restore_device_draft(saved);
                }
                app.deliveries = std::mem::take(&mut old.deliveries);
                for pending in app.deliveries.values_mut() {
                    pending.in_flight = false;
                }
                app.retained_uploads = std::mem::take(&mut old.retained_uploads);
                app.restore_retained_upload();
                old.host.shutdown();
                app.host.send(Command::LoginStatus(DIM_OAUTH_ID.into()));
                app.reflow_requested = true;
                leader_full = None;
                if full.is_some() {
                    full = Some(FullScreen::new(terminal.size(), synchronized));
                }
                status.forget();
                progress.forget();
                title.forget();
                dirty = true;
            }
        }
        if full.is_some() && app.shows_member() != leader_full.is_some() {
            if app.shows_member() {
                leader_full = full.replace(FullScreen::new(terminal.size(), synchronized));
            } else {
                full = leader_full.take();
                if let Some(full) = &mut full {
                    full.invalidate();
                }
            }
            dirty = true;
        }
        if let Some(Effect::EditManagement {
            area,
            target,
            text,
            seed,
        }) = app.take_management_effect()
        {
            if let Err(code) = edit_management(&mut app, &mut terminal, area, target, text, seed) {
                app.host.shutdown();
                return code;
            }
            status.forget();
            progress.forget();
            title.forget();
            dirty = true;
        }
        if let Some(code) = app.exit_code
            && !dirty
        {
            break code;
        }
        if app.revealing() {
            dirty = true;
        }
        if app
            .write_terminal_requests(|bytes| terminal.write(bytes))
            .is_err()
        {
            let code = terminal.lost();
            app.host.shutdown();
            return code;
        }
        if write_notifications(&mut app.notifications, &notify_terminal, |bytes| {
            terminal.write(bytes)
        })
        .is_err()
        {
            let code = terminal.lost();
            app.host.shutdown();
            return code;
        }
        let program_status = app.program_status();
        if let Some(report) = status.report(program_status.clone())
            && terminal.report_status(report).is_err()
        {
            let code = terminal.lost();
            app.host.shutdown();
            return code;
        }
        if let Some(bar) = progress.report(&program_status, Instant::now())
            && terminal.report_progress(bar).is_err()
        {
            let code = terminal.lost();
            app.host.shutdown();
            return code;
        }
        if let Some(bytes) = title.report(&program_status, app.topic().as_deref(), Instant::now())
            && terminal.write(&bytes).is_err()
        {
            let code = terminal.lost();
            app.host.shutdown();
            return code;
        }
        let mouse = app.mouse && full.is_some() && !app.native_selection();
        if !mouse && let Some(full) = &mut full {
            full.cancel_click();
        }
        if terminal.set_mouse(mouse).is_err() {
            let code = terminal.lost();
            app.host.shutdown();
            return code;
        }
        let now = terminal.now();
        let current = terminal.size();
        let laid_out = match &mut full {
            Some(full) => {
                if full.resize(current) {
                    wheel_deadline = None;
                    dirty = true;
                }
                (full.layout_cols(), current.1)
            }
            None => screen.size(),
        };
        if current != laid_out {
            match &mut resize {
                Some(pending) if pending.size == current => {}
                Some(pending) => {
                    pending.size = current;
                    pending.last = now;
                }
                None => {
                    resize = Some(PendingResize {
                        size: current,
                        first: now,
                        last: now,
                    })
                }
            }
        } else {
            resize = None;
        }
        let settled = resize.as_ref().is_some_and(|p| {
            now.duration_since(p.last) >= RESIZE_DEBOUNCE
                || now.duration_since(p.first) >= RESIZE_MAX_DELAY
        });
        let reflow = app.take_reflow_request();
        if let Some(full) = &mut full
            && (settled || reflow)
        {
            resize = None;
            let size = terminal.size();
            wheel_deadline = None;
            full.relayout(size.0);
            let frame = app.frame(size);
            let bytes = full.render(&frame, size, &app.palette, &app);
            if terminal.write(&bytes).is_err() || terminal.write_failed() {
                let code = terminal.lost();
                app.host.shutdown();
                return code;
            }
            dirty = false;
            scroll_pending = false;
            last_frame = Some(terminal.now());
        } else if settled || reflow {
            resize = None;
            let size = terminal.size();
            let keyboard = termux_height_only(
                screen.size().0,
                size,
                std::env::var_os("TERMUX_VERSION").is_some(),
            );
            if reflow || !keyboard {
                let rows = app.reflow_history(size.0 as usize);
                let frame = app.frame(size);
                let wanted = screen.wanted_for(size, frame.live.len());
                let mut bytes = screen.rewrite(size, &rows, wanted);
                bytes.extend(screen.render(&frame, size));
                if terminal.write(&bytes).is_err() || terminal.write_failed() {
                    let code = terminal.lost();
                    app.host.shutdown();
                    return code;
                }
                dirty = false;
                scroll_pending = false;
                last_frame = Some(terminal.now());
            } else {
                dirty = true;
            }
        }
        let until_frame = |at| FRAME_INTERVAL.saturating_sub(now.duration_since(at));
        let due = last_frame.is_none_or(|at| until_frame(at).is_zero()) && !terminal.writing();
        let mut draw = dirty && due && resize.is_none();
        let deadline = wheel_deadline.take();
        let ready = match deadline {
            Some(end) if now >= end => Some(Wait::Timeout),
            Some(_) if draw => Some(terminal.next_event(Duration::ZERO)),
            _ if scroll_pending && !draw && resize.is_none() => {
                let wait = last_frame
                    .map(until_frame)
                    .filter(|wait| !wait.is_zero())
                    .unwrap_or(FRAME_INTERVAL);
                let next = terminal.next_event(wait);
                draw = match next {
                    Wait::Event(InputEvent::Mouse(event)) => !event.is_wheel(),
                    Wait::Event(_) => true,
                    _ => false,
                };
                Some(next)
            }
            _ => None,
        };
        let scrolling = matches!(
            (&ready, &full),
            (Some(Wait::Event(InputEvent::Mouse(event))), Some(full))
                if full.transcript_wheel(*event)
        );
        if draw && !scrolling {
            let size = current;
            let frame = app.frame(size);
            let bytes = match &mut full {
                Some(full) => full.render(&frame, size, &app.palette, &app),
                None => screen.render(&frame, size),
            };
            if terminal.write(&bytes).is_err() || terminal.write_failed() {
                let code = terminal.lost();
                app.host.shutdown();
                return code;
            }
            dirty = false;
            scroll_pending = false;
            last_frame = Some(terminal.now());
            if let Some(full) = &mut full
                && !app.shows_member()
                && let Some(jump) = app.jump.take()
            {
                apply_jump(full, &app, jump);
                dirty = true;
            }
        }
        let wait = match (dirty && resize.is_none(), last_frame) {
            (true, Some(at)) if !terminal.writing() => until_frame(at),
            _ if terminal.writing() => FRAME_INTERVAL,
            _ => app.poll_interval(),
        };
        let wait = full
            .as_ref()
            .and_then(|full| full.click_wait(now))
            .map_or(wait, |due| wait.min(due));
        let wait = app
            .excerpts
            .values()
            .filter(|excerpt| excerpt.text != excerpt.next)
            .map(|excerpt| {
                Duration::from_millis(500).saturating_sub(now.duration_since(excerpt.at))
            })
            .fold(wait, Duration::min);
        let next = if let Some(next) = ready {
            next
        } else if app.initial.is_some() && last_frame.is_some() {
            Wait::Event(InputEvent::Submit)
        } else {
            terminal.next_event(wait)
        };
        if matches!(
            &next,
            Wait::Event(InputEvent::Key(_) | InputEvent::Paste(_) | InputEvent::Submit)
        ) && let Some(full) = &mut full
        {
            full.cancel_click();
        }
        match next {
            Wait::Lost => {
                let code = terminal.lost();
                app.host.shutdown();
                return code;
            }
            Wait::Timeout => {
                if terminal.write_failed() {
                    let code = terminal.lost();
                    app.host.shutdown();
                    return code;
                }
                if let Some(full) = &mut full {
                    dirty |= full.resize(terminal.size());
                    if let Some(click) = full.pending_click(&app, Instant::now()) {
                        dirty |= match click {
                            MouseOutcome::Click { block, row } => {
                                app.click(block, row, full.layout_cols() as usize)
                            }
                            MouseOutcome::Thought { key, body } => {
                                app.click_panel_thought(&key, body)
                            }
                            _ => false,
                        };
                    }
                }
                if app.tick() {
                    dirty = true;
                }
            }
            Wait::Event(InputEvent::Mouse(event)) => {
                let Some(full) = &mut full else {
                    continue;
                };
                dirty |= full.resize(terminal.size());
                scroll_pending |= event.is_wheel();
                match full.mouse(event, &app) {
                    MouseOutcome::Ignored => {}
                    MouseOutcome::Redraw => {
                        if full.transcript_wheel(event) {
                            wheel_deadline = Some(deadline.unwrap_or_else(|| {
                                let now = terminal.now();
                                let due = last_frame.map(|at| at + FRAME_INTERVAL);
                                due.filter(|at| *at > now).unwrap_or(now + FRAME_INTERVAL)
                            }));
                        }
                        dirty = true;
                    }
                    MouseOutcome::Earlier => {
                        if app.keyboard_free() && !app.shows_member() {
                            app.show_earlier(false);
                        }
                        dirty = true;
                    }
                    MouseOutcome::Overlay(rows) => {
                        app.scroll_overlay(rows);
                        dirty = true;
                    }
                    MouseOutcome::OverlayPick { row, id } => {
                        app.pick_overlay(row, &id);
                        dirty = true;
                    }
                    MouseOutcome::CopyMessage { block, text, media } => {
                        app.copy_user_message(block, text, media);
                        dirty = true;
                    }
                    MouseOutcome::Copy(text) => {
                        app.copying = None;
                        app.copied = None;
                        crate::media::clipboard::copy_local(&text);
                        if terminal
                            .write(&crate::media::clipboard::osc52(
                                &text,
                                crate::ui::terminal::in_tmux(),
                            ))
                            .is_err()
                        {
                            let code = terminal.lost();
                            app.host.shutdown();
                            return code;
                        }
                        app.set_notice(t("Copied to clipboard"));
                        dirty = true;
                    }
                    MouseOutcome::Activity(chip) => {
                        if app.prompt.is_none() && !app.composer.palette_open() {
                            match chip {
                                ActivityChip::Tasks | ActivityChip::Subagents => {
                                    app.open_tasks(Some(chip));
                                }
                                ActivityChip::Loops => {
                                    app.run_command("loop", "");
                                }
                            }
                        }
                        dirty = true;
                    }
                    MouseOutcome::Models => {
                        app.run_command("models", "");
                        dirty = true;
                    }
                    MouseOutcome::Composer { cell, area } => {
                        if mouse && app.prompt.is_none() && !app.composer.palette_open() {
                            full.clear_focus();
                            app.focus_line_task();
                            app.composer.click(cell, area);
                            dirty = true;
                        }
                    }
                    MouseOutcome::Thought { key, body } => {
                        dirty |= app.click_panel_thought(&key, body);
                    }
                    MouseOutcome::Click {
                        block: Some(block),
                        row,
                    } if full.card_at(&app, block, row).is_some() => {
                        let card = full.card_at(&app, block, row).expect("clicked card");
                        app.open_card(&card);
                        dirty = true;
                    }
                    MouseOutcome::Click { block, row } => {
                        if app.click(block, row, full.layout_cols() as usize) {
                            full.hold();
                        }
                        dirty = true;
                    }
                    MouseOutcome::Open(url) => {
                        let local = std::env::var_os("SSH_CONNECTION").is_none()
                            && std::env::var_os("SSH_TTY").is_none();
                        let opened = local && crate::commands::browser::open(&url);
                        app.set_notice(if opened {
                            t("Opened link").to_owned()
                        } else {
                            tf("Link: {url}", &[("url", &url)])
                        });
                        dirty = true;
                    }
                }
            }
            Wait::Event(InputEvent::Key(key))
                if app.shows_member()
                    && full.as_ref().is_some_and(|full| {
                        key.code == KeyCode::Esc
                            || matches!(key.code, KeyCode::Home | KeyCode::End)
                            || !full.focused() && matches!(key.code, KeyCode::Up | KeyCode::Down)
                    }) =>
            {
                let Some(full) = &mut full else { continue };
                match key.code {
                    KeyCode::Up => full.scroll(-1),
                    KeyCode::Down => full.scroll(1),
                    KeyCode::Home => full.scroll_to_top(),
                    KeyCode::End => full.follow(),
                    _ => {
                        app.handle(InputEvent::Key(key));
                    }
                }
                dirty = true;
            }
            Wait::Event(InputEvent::Key(key))
                if key.code == KeyCode::Esc && full.as_ref().is_some_and(FullScreen::selecting) =>
            {
                if let Some(full) = &mut full {
                    full.clear_selection();
                }
                dirty = true;
            }
            Wait::Event(InputEvent::Key(key))
                if full.is_some()
                    && (app.keyboard_free() || app.shows_member())
                    && ((key.code == KeyCode::Tab
                        && key.mods.0 == 0
                        && !app.line_title_visible())
                        || full.as_ref().is_some_and(FullScreen::focused)) =>
            {
                let Some(full) = &mut full else { continue };
                dirty = true;
                match key.code {
                    KeyCode::Tab | KeyCode::Up if key.mods.0 == 0 => full.focus_older(&app),
                    KeyCode::BackTab | KeyCode::Down => full.focus_newer(&app),
                    KeyCode::Tab => full.focus_newer(&app),
                    KeyCode::Esc => full.clear_focus(),
                    KeyCode::Enter | KeyCode::Char(' ')
                        if key.mods.0 == 0 && full.focused_tool().is_some() =>
                    {
                        let (block, row) = full.focused_tool().expect("picked tool");
                        if app.click(block, row, full.layout_cols() as usize) {
                            full.hold();
                        }
                    }
                    KeyCode::Enter if key.mods.0 == 0 && full.focused_card().is_some() => {
                        let card = full.focused_card().expect("picked card").to_owned();
                        app.open_card(&card);
                    }
                    KeyCode::Char('e') if key.mods.0 == 0 => {
                        if let Some(text) = full.focused_text(&app) {
                            app.set_draft(&text);
                        }
                        full.clear_focus();
                        full.follow();
                    }
                    KeyCode::Char(pressed @ ('b' | 'f')) if key.mods.0 == 0 => {
                        if let (Some(text), Some(at)) =
                            (full.focused_text(&app), full.focused_cut(&app))
                        {
                            let branch = full.focused_branch(&app);
                            if pressed == 'b' {
                                app.draft_line(branch.as_deref(), at, &text);
                            } else {
                                app.ask_fork(branch.as_deref(), at, text.clone(), Some(text));
                            }
                        }
                        full.clear_focus();
                        full.follow();
                    }
                    KeyCode::Char('q') if key.mods.0 == 0 => {
                        if let Some(text) = full.focused_text(&app) {
                            app.quote_into_composer(&text);
                        }
                        full.clear_focus();
                        full.follow();
                    }
                    _ => {
                        full.clear_focus();
                        match app.handle(InputEvent::Key(key)) {
                            Outcome::Exit(code) => break code,
                            Outcome::Web => {
                                app.host.send(Command::ToggleWeb);
                                dirty = true;
                            }
                            _ => {}
                        }
                    }
                }
            }
            Wait::Event(InputEvent::Key(key))
                if full.is_some()
                    && (app.keyboard_free() || app.shows_member())
                    && key.mods.0 == 0
                    && (matches!(key.code, KeyCode::PageUp | KeyCode::PageDown)
                        || (matches!(key.code, KeyCode::Home | KeyCode::End)
                            && app.composer.is_empty()
                            && !app.line_title_focused())) =>
            {
                if let Some(full) = &mut full {
                    if key.code == KeyCode::PageUp && full.at_top() && !app.shows_member() {
                        app.show_earlier(false);
                    } else {
                        match key.code {
                            KeyCode::Home => full.scroll_to_top(),
                            KeyCode::End => full.follow(),
                            code => full.page(code == KeyCode::PageDown),
                        }
                    }
                }
                dirty = true;
            }
            Wait::Event(event) => match app.handle(event) {
                Outcome::Continue => {
                    if let Some(full) = &mut full
                        && leader_full.is_none()
                        && !app.shows_member()
                        && let Some(jump) = app.jump.take()
                    {
                        apply_jump(full, &app, jump);
                    }
                    dirty = true;
                }
                Outcome::SwitchMode => {
                    let leaving = full.take();
                    let entering = leaving.is_none();
                    if let Some(mut leaving) = leaving {
                        let _ = terminal.write(&leaving.leave());
                    } else {
                        let _ = terminal.write(&screen.erase_live());
                    }
                    if terminal.set_fullscreen(entering).is_err() {
                        let code = terminal.lost();
                        app.host.shutdown();
                        return code;
                    }
                    if entering {
                        full = Some(FullScreen::new(terminal.size(), synchronized));
                    } else {
                        screen = Screen::new(terminal.size(), synchronized);
                    }
                    app.set_fullscreen(entering);
                    dirty = true;
                }
                Outcome::Edit {
                    area,
                    target,
                    text,
                    seed,
                } => {
                    if let Err(code) =
                        edit_management(&mut app, &mut terminal, area, target, text, seed)
                    {
                        app.host.shutdown();
                        return code;
                    }
                    status.forget();
                    progress.forget();
                    title.forget();
                    dirty = true;
                }
                Outcome::EditPrompt {
                    field,
                    text,
                    revision,
                } => {
                    if let Err(code) = edit_prompt(&mut app, &mut terminal, field, text, revision) {
                        app.host.shutdown();
                        return code;
                    }
                    status.forget();
                    progress.forget();
                    title.forget();
                    dirty = true;
                }
                Outcome::Exit(code) => break code,
                Outcome::Web => {
                    app.host.send(Command::ToggleWeb);
                    dirty = true;
                }
            },
        }
    };
    let mut bytes = match &mut full {
        Some(full) => {
            let _ = terminal.write(&full.leave());
            let _ = terminal.set_fullscreen(false);
            Vec::new()
        }
        None => screen.leave(),
    };
    let resume =
        (app.session_active() && !app.session_id.is_empty()).then(|| app.session_id.clone());
    let request = app.update_requested.then(|| UpdateRequest {
        fullscreen: app.fullscreen,
        session_id: (!app.session_id.is_empty()).then(|| app.session_id.clone()),
        draft: app.capture_update_drafts(),
    });
    if request.is_some() {
        bytes.extend(b"\r\n");
    } else {
        bytes.extend(
            format!("\r\n{}\r\n", goodbye_panel(resume.as_deref()).join("\r\n")).into_bytes(),
        );
    }
    let _ = terminal.write(&bytes);
    terminal.leave();
    if let Some(request) = request {
        let _ = update.send(request);
    }
    app.host.shutdown();
    code
}

pub(super) struct ThemeContext {
    pub(super) mode: crate::ui::theme::ColorMode,
    pub(super) appearance: crate::ui::theme::Appearance,
    pub(super) background: Option<String>,
    pub(super) active: String,
}

pub(super) struct PendingResize {
    pub(super) size: (u16, u16),
    pub(super) first: Instant,
    pub(super) last: Instant,
}

pub(super) enum TerminalRequest {
    ReadClipboard(Vec<u8>),
    Copy { text: String, shortened: bool },
}

pub(super) enum Outcome {
    Continue,
    SwitchMode,
    Edit {
        area: Area,
        target: WriteTarget,
        text: String,
        seed: Option<serde_json::Value>,
    },
    EditPrompt {
        field: PromptField,
        text: String,
        revision: String,
    },
    Web,
    Exit(i32),
}

pub(super) fn edit_prompt(
    app: &mut App,
    terminal: &mut Terminal,
    field: PromptField,
    text: String,
    revision: String,
) -> std::result::Result<(), i32> {
    let draft = match app.prompt_draft.as_ref().map(|(kept, _)| *kept) {
        Some(kept) if kept == field => app.prompt_draft.take().expect("the kept prompt draft").1,
        _ => match editor::Draft::open_text(&app.home, field.key(), "md", &text) {
            Ok(draft) => draft,
            Err(error) => {
                app.set_notice(error);
                return Ok(());
            }
        },
    };
    let path = draft.path().display().to_string();
    let mut command = editor::command(draft.path());
    let program = command.get_program().to_string_lossy().into_owned();
    let ran = match terminal.run_external(&mut command) {
        Ok(ran) => ran,
        Err(_) => return Err(terminal.lost()),
    };
    match ran {
        Ok(status) if status.success() => {}
        Ok(status) => {
            app.prompt_draft = Some((field, draft));
            app.set_notice(format!(
                "{} Nothing was written. Your text is kept in {path}.",
                editor::exited(status)
            ));
            return Ok(());
        }
        Err(error) => {
            app.prompt_draft = Some((field, draft));
            app.set_notice(format!("{program}: {error}"));
            return Ok(());
        }
    }
    let text = match draft.text() {
        Ok(text) => text,
        Err(error) => {
            app.prompt_draft = Some((field, draft));
            app.set_notice(format!("{error} Your text is kept in {path}."));
            return Ok(());
        }
    };
    if text.trim().is_empty() {
        draft.remove();
        app.set_notice(format!(
            "An empty draft writes nothing; press r on {} to reset it",
            field.key()
        ));
        return Ok(());
    }
    let current = app
        .prompt_setting
        .as_ref()
        .and_then(|setting| setting.text(field))
        .unwrap_or_default();
    if text == current {
        draft.remove();
        app.set_notice(format!("{}: unchanged", field.key()));
        return Ok(());
    }
    let request = app.next_prompt_request;
    app.next_prompt_request = app.next_prompt_request.wrapping_add(1);
    app.pending_prompt = Some(PendingPrompt {
        request,
        field,
        draft: Some(draft),
    });
    app.host.send(Command::SavePromptSetting {
        field,
        text,
        revision,
        request,
    });
    Ok(())
}

pub(super) fn edit_management(
    app: &mut App,
    terminal: &mut Terminal,
    area: Area,
    target: WriteTarget,
    text: String,
    seed: Option<serde_json::Value>,
) -> std::result::Result<(), i32> {
    let (target, draft, seed, reopened) = match app.kept_draft(&area, &target) {
        Some((target, draft, seed)) => (target, draft, seed, true),
        None => {
            let draft = match editor::Draft::open(&app.home, area.clone(), &text) {
                Ok(draft) => draft,
                Err(error) => {
                    if let Some(Prompt::Management(panel)) = &mut app.prompt {
                        panel.failed(error);
                    }
                    return Ok(());
                }
            };
            (target, draft, seed, false)
        }
    };
    let mut command = editor::command(draft.path());
    let program = command.get_program().to_string_lossy().into_owned();
    let ran = match terminal.run_external(&mut command) {
        Ok(ran) => ran,
        Err(_) => return Err(terminal.lost()),
    };
    app.write_draft(
        ManagementDraft {
            area,
            target,
            draft,
            seed,
        },
        reopened,
        program,
        ran,
    );
    app.request_reflow();
    Ok(())
}
