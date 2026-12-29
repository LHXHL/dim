use super::*;

#[test]
pub(super) fn narrow_composers_display_and_submit_the_whole_draft() {
    use crate::ui::render::panel::strip_escapes;

    for fullscreen in [false, true] {
        for cols in [32, 40, 48, 80] {
            for draft in [
                "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789",
                "检查手机窄屏输入框完整显示中文以及/work/project/crates/dim-cli/src/ui/tui.rs",
            ] {
                let mut drawn = Drawn::new((cols, 24), None, true);
                let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
                drawn.app.host = Box::new(Recorder(sent.clone()));
                drawn.app.fullscreen = fullscreen;
                drawn.app.composer.set_draft(draft);
                let frame = drawn.app.frame(drawn.size);
                let shown: String = frame
                    .live
                    .iter()
                    .map(|row| strip_escapes(row))
                    .filter_map(|row| {
                        row.strip_prefix(" │ ")
                            .and_then(|row| row.strip_suffix(" │"))
                            .map(|row| row.trim().trim_start_matches("› ").to_owned())
                    })
                    .collect();
                assert_eq!(shown, draft, "{cols} columns, fullscreen={fullscreen}");
                drawn.key(KeyCode::Enter);
                assert!(matches!(
                    sent.borrow().last(),
                    Some(Command::Submit { text, .. }) if text == draft
                ));
            }
        }
    }
}

#[test]
pub(super) fn short_narrow_command_menus_keep_the_query_and_selection_visible() {
    use crate::ui::render::panel::visible_width;

    for locale in [i18n::Locale::En, i18n::Locale::ZhCn] {
        i18n::set(locale);
        for fullscreen in [false, true] {
            for size in [(32, 8), (40, 10), (32, 12), (40, 12), (48, 24), (80, 24)] {
                let mut drawn = Drawn::new(size, None, true);
                drawn.app.fullscreen = fullscreen;
                drawn.key(KeyCode::Char('/'));
                let commands =
                    crate::ui::composer::palette::filter_commands("/", drawn.app.context());
                for command in commands {
                    let command = format!("/{}", command.name);
                    let frame = drawn.app.frame(size);
                    let rows = frame.overlay.as_ref().map_or(&frame.live, |o| &o.rows);
                    let width = frame
                        .overlay
                        .as_ref()
                        .map_or(size.0 as usize, |o| visible_width(&o.rows[0]));
                    assert!(
                        rows.iter().all(|row| visible_width(row) <= width),
                        "{size:?} fullscreen={fullscreen}: {rows:?}"
                    );
                    let mut emu =
                        crate::ui::render::testterm::Emu::new(size.0 as usize, size.1 as usize);
                    let bytes = if fullscreen {
                        FullScreen::new(size, true).render(
                            &frame,
                            size,
                            &drawn.app.palette,
                            &drawn.app,
                        )
                    } else {
                        Screen::new(size, true).render(&frame, size)
                    };
                    emu.feed(&bytes);
                    let text = emu.rows_text().join("\n");
                    assert!(
                        text.contains(&command),
                        "{size:?} fullscreen={fullscreen}: {text}"
                    );
                    let query = if fullscreen { "> " } else { "› /" };
                    assert!(text.contains(query), "query visible: {text}");
                    if fullscreen {
                        let dock = frame.live.len() - frame.dock;
                        assert!(
                            frame.overlay.as_ref().unwrap().rows.len() + dock <= size.1 as usize,
                            "palette fits above composer"
                        );
                    }
                    drawn.key(KeyCode::Down);
                }
                if fullscreen {
                    drawn
                        .app
                        .composer
                        .set_command_draft(&format!("/{}", "abcdefghij".repeat(4)));
                    let frame = drawn.app.frame(size);
                    let bytes = FullScreen::new(size, true).render(
                        &frame,
                        size,
                        &drawn.app.palette,
                        &drawn.app,
                    );
                    let mut emu =
                        crate::ui::render::testterm::Emu::new(size.0 as usize, size.1 as usize);
                    emu.feed(&bytes);
                    let text = emu.rows_text().join("\n");
                    assert!(
                        text.contains("> abcdefghij"),
                        "long query visible: {size:?}: {text}"
                    );
                }
            }
        }
    }
    i18n::set(i18n::Locale::En);
}

#[test]
pub(super) fn list_panels_keep_their_row_budget_on_short_screens() {
    use crate::model::session::{
        ActionKind, Area, ExecutionSnapshot, ManagementAction, ManagementEntry, ManagementGroup,
        ManagementReply, ManagementRequest, ManagementResult, ManagementView, SessionItem,
    };
    use crate::model::view::{LineState, LineView, ViewSnapshot};
    use crate::ui::render::panel::{strip_escapes, visible_width};

    let sessions = || {
        let mut panel = SessionsPanel::new(false);
        panel.set_items(Ok((0..11)
            .map(|i| SessionItem {
                id: format!("s{i}"),
                title: Some(format!("item{i}")),
                preview: None,
                cwd: "/work".into(),
                updated_at: u64::MAX,
                model: "p/m".into(),
                origin: None,
                closed: false,
            })
            .collect()));
        Prompt::Sessions(Box::new(panel))
    };
    let workflow = || {
        let mut panel = ManagementPanel::new(Area::Workflow, None);
        panel.set_result(&ManagementReply {
            request: ManagementRequest {
                area: Area::Workflow,
                action: ManagementAction::List,
            },
            result: ManagementResult::View {
                view: Box::new(ManagementView {
                    actions: vec![ActionKind::Reload],
                    groups: vec![ManagementGroup {
                        heading: "user".into(),
                        entries: vec![ManagementEntry {
                            id: "cleanup".into(),
                            source: None,
                            label: "cleanup".into(),
                            detail: vec!["Runs first.".into()],
                            enabled: Some(true),
                            states: Vec::new(),
                            actions: vec![ActionKind::Toggle],
                            remove_verb: Default::default(),
                            document: None,
                            run: None,
                        }],
                    }],
                    ..ManagementView::default()
                }),
                note: None,
            },
        });
        Prompt::Management(Box::new(panel))
    };
    let lines = || {
        let snapshot = ViewSnapshot {
            session_id: "s1".into(),
            projection_id: 3,
            focus: "b-7c".into(),
            lines: vec![
                LineView {
                    id: "main".into(),
                    parent: None,
                    title: None,
                    purpose: String::new(),
                    state: LineState::Main,
                    running: Some(false),
                    branch_point: None,
                    cut: None,
                },
                LineView {
                    id: "b-7c".into(),
                    parent: Some("main".into()),
                    title: None,
                    purpose: "parser race".into(),
                    state: LineState::Working,
                    running: Some(true),
                    branch_point: None,
                    cut: None,
                },
            ],
            ..ViewSnapshot::default()
        };
        let mut panel = LinesPanel::new(&snapshot);
        let key =
            |code| crate::ui::terminal::KeyEvent::new(code, crate::ui::terminal::Modifiers::NONE);
        panel.handle_key(key(KeyCode::Char('x')));
        Prompt::Lines(Box::new(panel))
    };
    let permissions = || {
        Prompt::Approvals(ApprovalsPanel::new(
            Some(&dim_agent_types::PermissionPolicy {
                preset: dim_agent_types::PermissionPreset::WorkspaceWrite,
                ..Default::default()
            }),
            CommandBoundary {
                execution: Some(ExecutionSnapshot {
                    revision: "r1".into(),
                    sandbox: true,
                    network: true,
                }),
                ..CommandBoundary::on(None)
            },
        ))
    };
    let render = |prompt: &Prompt, app: &App, width: usize, rows: usize| match prompt {
        Prompt::Sessions(panel) => panel.render(width, rows, &app.palette),
        Prompt::Management(panel) => panel.render(width, rows, &app.palette),
        Prompt::Lines(panel) => panel.render(width, rows, &app.palette, &app.markdown),
        Prompt::Approvals(panel) => panel.render(width, rows, &app.palette),
        _ => unreachable!(),
    };

    let composer_rows = |frame: &crate::ui::render::screen::Frame| {
        let live: Vec<String> = frame.live.iter().map(|row| strip_escapes(row)).collect();
        let start = frame.dock + 1;
        let end = (start..live.len())
            .find(|&row| live[row].trim_start().starts_with('╰'))
            .unwrap_or(live.len() - 1);
        end + 1 - start
    };

    let sweep = |fullscreen: bool,
                 open: &dyn Fn() -> Prompt,
                 title: &str,
                 selected: &str,
                 keys: &str,
                 notes: bool| {
        let mut drawn = Drawn::new((40, 8), None, true);
        drawn.app.fullscreen = fullscreen;
        let max_panel_rows = if fullscreen {
            OVERLAY_MAX_ROWS
        } else {
            live_panel_rows(usize::MAX, 0, 0)
        };
        let mut expected_rows = None;
        let mut reached = false;
        let mut budgets = Vec::new();
        for height in 8..=60u16 {
            let size = (40, height);
            drawn.app.composer.set_draft("l1\nl2\nl3\nl4\nl5\nl6\nl7");
            drawn.app.prompt = Some(open());
            let frame = drawn.app.frame(size);
            let budget = if fullscreen {
                overlay_panel_rows(size.1 as usize, composer_rows(&frame))
            } else {
                live_panel_rows(
                    crate::ui::render::live_row_budget(
                        size.1 as usize,
                        crate::ui::render::screen::MIN_HISTORY_ROWS as usize,
                    ),
                    composer_rows(&frame),
                    1,
                )
            };
            budgets.push(budget);
            let live: Vec<String> = frame.live.iter().map(|row| strip_escapes(row)).collect();
            let mut top = 0;
            let panel: Vec<String> = if fullscreen {
                let overlay = frame
                    .overlay
                    .as_ref()
                    .unwrap_or_else(|| panic!("no overlay for {title}"));
                overlay.rows.iter().map(|row| strip_escapes(row)).collect()
            } else {
                match live
                    .iter()
                    .rposition(|row| row.contains(&format!("╭─ {title}")))
                {
                    Some(panel_top) => {
                        top = panel_top;
                        live[top..live.len() - 1].to_vec()
                    }
                    None => Vec::new(),
                }
            };
            assert!(
                panel.len() <= budget,
                "{title} {size:?} fullscreen={fullscreen}: {} rows drawn of {budget}: {panel:#?}",
                panel.len()
            );
            assert_eq!(
                panel.is_empty(),
                budget < 2,
                "{title} {size:?} fullscreen={fullscreen}: a {budget}-row budget drew {} rows: {live:#?}",
                panel.len()
            );
            if expected_rows.is_none() && !panel.is_empty() {
                expected_rows = Some(
                    render(
                        &open(),
                        &drawn.app,
                        visible_width(&panel[0]),
                        max_panel_rows,
                    )
                    .len(),
                );
            }
            let text = panel.join("\n");
            if !panel.is_empty() {
                assert!(
                    text.contains(keys),
                    "{title} {size:?} fullscreen={fullscreen}: the closing key: {text}"
                );
            }
            if fullscreen {
                let dock = frame.live.len() - frame.dock;
                let overlay = frame.overlay.as_ref().unwrap().rows.len();
                assert!(
                    overlay + dock <= size.1 as usize,
                    "{title} {size:?} fullscreen: {overlay} rows and a {dock}-row dock: {text}"
                );
            } else {
                assert!(
                    frame.live.len() <= size.1 as usize,
                    "{title} {size:?}: {} live rows: {text}",
                    frame.live.len()
                );
            }
            if panel.len() >= 3 {
                assert!(
                    panel.iter().any(|row| row.contains(selected)
                        && !row.contains("End line")
                        && !row.contains("y end it")),
                    "{title} {size:?} fullscreen={fullscreen}: the selection: {text}"
                );
            }
            if notes {
                let entries = [
                    "Permission mode",
                    "Read only",
                    "Workspace write",
                    "Auto review",
                    "Full access",
                    "Network access",
                    "Command rules",
                    "Workspace grants",
                ];
                let rows = panel
                    .iter()
                    .filter(|row| entries.iter().any(|entry| row.contains(entry)))
                    .count();
                let note = panel.iter().any(|row| row.contains("Current session;"));
                assert!(
                    !note || rows >= 3,
                    "{title} {size:?} fullscreen={fullscreen}: {rows} list rows beside a note: {text}"
                );
            }
            if matches!(
                drawn.app.prompt,
                Some(Prompt::Sessions(_) | Prompt::Lines(_))
            ) {
                let query = panel
                    .iter()
                    .position(|row| row.trim_start().starts_with("│ > "));
                let caret = if fullscreen {
                    frame.overlay.as_ref().unwrap().cursor
                } else {
                    frame.cursor
                };
                assert_eq!(
                    caret.map(|(row, _)| row as usize),
                    query.map(|row| row + top),
                    "{title} {size:?} fullscreen={fullscreen}: the query cursor: {text}"
                );
            }
            let bytes = if fullscreen {
                FullScreen::new(size, true).render(&frame, size, &drawn.app.palette, &drawn.app)
            } else {
                Screen::new(size, true).render(&frame, size)
            };
            let mut emu = crate::ui::render::testterm::Emu::new(size.0 as usize, size.1 as usize);
            emu.feed(&bytes);
            let screen = emu.rows_text().join("\n").replace('\0', "");
            let screen_rows: Vec<&str> = screen.lines().collect();
            for row in live.iter().skip(frame.dock + 1).take(composer_rows(&frame)) {
                let row = row.trim_end();
                assert!(
                    screen_rows.iter().any(|line| line.trim_end() == row),
                    "{title} {size:?} fullscreen={fullscreen}: the composer row {row:?} is cut: {screen}"
                );
            }
            if !panel.is_empty() {
                assert!(
                    screen.contains(keys),
                    "{title} {size:?} fullscreen={fullscreen}: the keys: {screen}"
                );
            }
            if expected_rows.is_some_and(|rows| panel.len() == rows) {
                reached = true;
                break;
            }
        }
        for budget in [0, 1, 2] {
            assert!(
                budgets.contains(&budget),
                "{title} fullscreen={fullscreen}: never gave the panel {budget} rows: {budgets:?}"
            );
        }
        assert!(
            reached,
            "{title} fullscreen={fullscreen}: never reached {expected_rows:?} rows"
        );
    };

    for fullscreen in [false, true] {
        sweep(
            fullscreen,
            &sessions,
            "Sessions",
            "item0",
            "Esc close",
            false,
        );
        sweep(
            fullscreen,
            &workflow,
            "Workflow",
            "cleanup",
            "Esc close",
            false,
        );
        sweep(fullscreen, &lines, "Lines", "b-7c", "y end it", false);
        sweep(
            fullscreen,
            &permissions,
            "Permissions",
            "Workspace write",
            "Esc close",
            true,
        );
    }
}

#[test]
pub(super) fn short_management_panels_keep_the_composer_and_key_hint() {
    use crate::model::session::{
        ActionKind, Area, ManagementAction, ManagementEntry, ManagementGroup, ManagementReply,
        ManagementRequest, ManagementResult, ManagementView,
    };
    let view = || ManagementView {
        actions: vec![ActionKind::Reload, ActionKind::Add],
        groups: vec![ManagementGroup {
            heading: "user".into(),
            entries: vec![ManagementEntry {
                id: "review-and-fix".into(),
                source: None,
                label: "review-and-fix".into(),
                detail: vec!["Runs the review first.".into()],
                enabled: Some(true),
                states: Vec::new(),
                actions: vec![
                    ActionKind::Toggle,
                    ActionKind::Edit,
                    ActionKind::Run,
                    ActionKind::Inspect,
                ],
                remove_verb: Default::default(),
                document: None,
                run: None,
            }],
        }],
        ..ManagementView::default()
    };
    for fullscreen in [false, true] {
        for size in [(32, 8), (40, 10), (32, 12)] {
            let mut drawn = Drawn::new(size, None, true);
            drawn.app.fullscreen = fullscreen;
            drawn.app.composer.set_draft("draft");
            let mut panel = ManagementPanel::new(Area::Workflow, None);
            panel.set_result(&ManagementReply {
                request: ManagementRequest {
                    area: Area::Workflow,
                    action: ManagementAction::List,
                },
                result: ManagementResult::View {
                    view: Box::new(view()),
                    note: None,
                },
            });
            drawn.app.prompt = Some(Prompt::Management(Box::new(panel)));
            let frame = drawn.app.frame(size);
            let bytes = if fullscreen {
                FullScreen::new(size, true).render(&frame, size, &drawn.app.palette, &drawn.app)
            } else {
                Screen::new(size, true).render(&frame, size)
            };
            let mut emu = crate::ui::render::testterm::Emu::new(size.0 as usize, size.1 as usize);
            emu.feed(&bytes);
            let text = emu.rows_text().join("\n").replace('\0', "");
            assert!(
                text.contains("draft"),
                "{size:?} fullscreen={fullscreen}: the composer: {text}"
            );
            assert!(
                text.contains("review"),
                "{size:?} fullscreen={fullscreen}: the selected entry: {text}"
            );
            assert!(
                text.contains("Esc close"),
                "{size:?} fullscreen={fullscreen}: the keys: {text}"
            );
            if size.0 >= 40 {
                assert!(
                    text.contains("Enter toggle"),
                    "{size:?} fullscreen={fullscreen}: the action keys: {text}"
                );
            }
        }
    }
}

#[test]
pub(super) fn narrow_update_dialogs_keep_actions_and_full_details_accessible() {
    use crate::ui::render::panel::visible_width;

    let shown = |drawn: &mut Drawn| {
        let size = drawn.size;
        let frame = drawn.app.frame(size);
        assert!(
            frame
                .live
                .iter()
                .all(|row| visible_width(row) <= size.0 as usize)
        );
        let bytes = if drawn.app.fullscreen {
            FullScreen::new(size, true).render(&frame, size, &drawn.app.palette, &drawn.app)
        } else {
            Screen::new(size, true).render(&frame, size)
        };
        let mut emu = crate::ui::render::testterm::Emu::new(size.0 as usize, size.1 as usize);
        emu.feed(&bytes);
        let text = emu.rows_text().join("\n").replace('\0', "");
        for expected in [t("Update available"), "Enter", "Esc", "╰"] {
            assert!(
                text.contains(expected),
                "{size:?}: {expected:?} missing: {text}"
            );
        }
        text
    };
    for locale in [i18n::Locale::En, i18n::Locale::ZhCn] {
        i18n::set(locale);
        for fullscreen in [false, true] {
            for size in [
                (32, 8),
                (40, 10),
                (32, 12),
                (40, 12),
                (40, 24),
                (48, 24),
                (80, 24),
            ] {
                let mut drawn = Drawn::new(size, None, true);
                drawn.app.fullscreen = fullscreen;
                let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
                drawn.app.host = Box::new(Recorder(sent.clone()));
                let offer = crate::commands::update::Offer {
                    current: "0.12.0-alpha.123".into(),
                    version: "0.12.0-alpha.124".into(),
                    manual: "dima update".into(),
                    direct: false,
                };
                drawn.app.apply(Update::Upgrade(offer.clone()));
                assert!(shown(&mut drawn).contains(&format!("› {}", t("Skip this version"))));
                drawn.key(KeyCode::Tab);
                assert!(shown(&mut drawn).contains(&format!("› {}", t("Close"))));
                drawn.key(KeyCode::Tab);
                let mut details = String::new();
                for _ in 0..30 {
                    details.push_str(&shown(&mut drawn));
                    drawn.key(KeyCode::Down);
                }
                let details: String = details
                    .chars()
                    .filter(|c| !c.is_whitespace() && *c != '│')
                    .collect();
                assert!(details.contains(&offer.current));
                assert!(details.contains("dimaupdate"));
                drawn.size = (80, 24);
                assert!(shown(&mut drawn).contains(&offer.current));
                drawn.size = size;
                drawn.key(KeyCode::Enter);
                assert!(
                    sent.borrow().is_empty(),
                    "the dialog sends nothing to install"
                );
                assert_eq!(
                    drawn.app.notice.as_ref().unwrap().0,
                    tf("Skipped {version}.", &[("version", &offer.version)])
                );
                assert!(drawn.app.prompt.is_none());
            }
        }
    }
    i18n::set(i18n::Locale::En);
}

#[test]
pub(super) fn localized_update_dialogs_fit_very_narrow_terminals() {
    use crate::ui::render::panel::visible_width;

    for (locale, _, _) in i18n::LOCALES {
        i18n::set(locale);
        for fullscreen in [false, true] {
            for cols in [24, 28, 32] {
                let size = (cols, 12);
                let mut drawn = Drawn::new(size, None, true);
                drawn.app.fullscreen = fullscreen;
                drawn
                    .app
                    .apply(Update::Upgrade(crate::commands::update::Offer {
                        current: "1.0.0".into(),
                        version: "2.0.0".into(),
                        manual: "dima update".into(),
                        direct: true,
                    }));
                let frame = drawn.app.frame(size);
                assert!(
                    frame
                        .live
                        .iter()
                        .all(|row| visible_width(row) <= cols as usize)
                );
                let bytes = if fullscreen {
                    FullScreen::new(size, true).render(&frame, size, &drawn.app.palette, &drawn.app)
                } else {
                    Screen::new(size, true).render(&frame, size)
                };
                let mut emu = crate::ui::render::testterm::Emu::new(cols as usize, 12);
                emu.feed(&bytes);
                let rows = emu.rows_text();
                let title: String = t("Update available").chars().take(4).collect();
                assert!(
                    rows.iter().any(|row| row.trim_start().starts_with("╭─ ")
                        && row.replace('\0', "").contains(&title)),
                    "{locale:?} {size:?}: {rows:?}"
                );
                let text = rows.join("\n");
                assert!(text.contains("Enter") && text.contains("Esc"), "{text}");
                drawn.key(KeyCode::Esc);
                assert!(drawn.app.prompt.is_none());
            }
        }
    }
    i18n::set(i18n::Locale::En);
}

#[test]
pub(super) fn update_now_leaves_the_interface_once_the_session_is_idle() {
    let offer = crate::commands::update::Offer {
        current: "0.1.0-alpha.25".into(),
        version: "0.1.0-alpha.26".into(),
        manual: "dima update".into(),
        direct: true,
    };
    for fullscreen in [false, true] {
        let mut drawn = Drawn::new((80, 24), None, true);
        drawn.app.fullscreen = fullscreen;
        let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        drawn.app.host = Box::new(Recorder(sent.clone()));

        drawn.app.run_command("update", "");
        assert!(matches!(sent.borrow().last(), Some(Command::CheckUpdate)));
        drawn.app.apply(Update::UpgradeChecked(Ok(None)));
        assert!(drawn.app.prompt.is_none());
        assert!(drawn.app.reports.iter().any(|block| matches!(
            block,
            Block::Status { text, .. } if text.contains("is up to date")
        )));

        drawn
            .app
            .apply(Update::UpgradeChecked(Ok(Some(offer.clone()))));
        let screen = drawn.app.frame((80, 24)).live.join("\n");
        assert!(screen.contains("› Update now"), "{screen}");
        assert!(screen.contains("Skip this version"), "{screen}");
        assert!(!screen.contains("dima update"), "{screen}");

        drawn.app.snapshot = Some(ViewSnapshot {
            session_id: "s1".into(),
            running: true,
            lines: vec![line_view("main", LineState::Main, Some(true))],
            ..ViewSnapshot::default()
        });
        assert!(matches!(
            drawn.app.handle(InputEvent::Key(KeyEvent::new(
                KeyCode::Enter,
                Modifiers::NONE
            ))),
            Outcome::Continue
        ));
        assert!(!drawn.app.update_requested);
        let screen = drawn.app.frame((80, 24)).live.join("\n");
        assert!(
            screen.contains("Finish or stop the current work"),
            "{screen}"
        );

        drawn.app.snapshot = Some(ViewSnapshot {
            session_id: "s1".into(),
            lines: vec![line_view("main", LineState::Main, Some(false))],
            ..ViewSnapshot::default()
        });
        let screen = drawn.app.frame((80, 24)).live.join("\n");
        assert!(
            !screen.contains("Finish or stop the current work"),
            "{screen}"
        );
        assert!(matches!(
            drawn.app.handle(InputEvent::Key(KeyEvent::new(
                KeyCode::Enter,
                Modifiers::NONE
            ))),
            Outcome::Exit(0)
        ));
        assert!(drawn.app.update_requested);
    }
}

#[test]
pub(super) fn update_now_proceeds_during_a_running_turn_when_daemon_supports_drain() {
    let offer = crate::commands::update::Offer {
        current: "0.1.0-alpha.27".into(),
        version: "0.1.0-alpha.28".into(),
        manual: "dima update".into(),
        direct: true,
    };
    for fullscreen in [false, true] {
        let mut drawn = Drawn::new((80, 24), None, true);
        drawn.app.fullscreen = fullscreen;
        drawn.app.apply(Update::DaemonCapabilities {
            can_drain: true,
            environments_supported: false,
        });
        drawn.app.apply(Update::Upgrade(offer.clone()));
        drawn.app.snapshot = Some(ViewSnapshot {
            session_id: "s1".into(),
            running: true,
            lines: vec![line_view("main", LineState::Main, Some(true))],
            ..ViewSnapshot::default()
        });
        assert!(matches!(
            drawn.app.handle(InputEvent::Key(KeyEvent::new(
                KeyCode::Enter,
                Modifiers::NONE
            ))),
            Outcome::Exit(0)
        ));
        assert!(drawn.app.update_requested);
    }
}

#[test]
pub(super) fn a_resumed_switch_keeps_the_update_offer() {
    let offer = || crate::commands::update::Offer {
        current: "0.1.0-alpha.27".into(),
        version: "0.1.0-alpha.28".into(),
        manual: "dima update".into(),
        direct: true,
    };
    for fullscreen in [false, true] {
        let mut drawn = Drawn::new((80, 24), None, true);
        drawn.app.fullscreen = fullscreen;
        drawn.app.apply(Update::Upgrade(offer()));
        assert!(matches!(drawn.app.prompt, Some(Prompt::Upgrade(_))));
        drawn.app.apply(Update::Switched {
            session_id: "s2".into(),
            kind: SwitchKind::Resumed,
            cwd: None,
        });
        assert!(
            matches!(drawn.app.prompt, Some(Prompt::Upgrade(_))),
            "fullscreen={fullscreen}: the switch dropped the offer"
        );
        let screen = drawn.app.frame((80, 24)).live.join("\n");
        assert!(screen.contains(t("Update available")), "{screen}");
    }
}

pub(super) fn switched_placeholder(session_id: &str) -> ViewSnapshot {
    let mut snapshot = crate::projection::Projection::default().snapshot();
    snapshot.lines = vec![line_view("main", LineState::Main, None)];
    snapshot.focus = "main".into();
    snapshot.session_id = session_id.into();
    snapshot.task_history_loading = 1;
    snapshot
}

pub(super) fn line_view(id: &str, state: LineState, running: Option<bool>) -> LineView {
    LineView {
        id: id.into(),
        parent: (id != "main").then(|| "main".into()),
        title: None,
        purpose: String::new(),
        state,
        running,
        branch_point: None,
        cut: None,
    }
}

pub(super) fn session_snapshot(focus: &str, lines: Vec<LineView>) -> ViewSnapshot {
    ViewSnapshot {
        session_id: "s2".into(),
        focus: focus.into(),
        lines,
        ..ViewSnapshot::default()
    }
}

pub(super) fn update_offer() -> crate::commands::update::Offer {
    crate::commands::update::Offer {
        current: "0.1.0-alpha.29".into(),
        version: "0.1.0-alpha.30".into(),
        manual: "dima update".into(),
        direct: true,
    }
}

pub(super) fn enter(drawn: &mut Drawn) -> Outcome {
    drawn.app.handle(InputEvent::Key(KeyEvent::new(
        KeyCode::Enter,
        Modifiers::NONE,
    )))
}

#[test]
pub(super) fn update_now_waits_for_the_switched_sessions_first_snapshot() {
    for fullscreen in [false, true] {
        let mut drawn = Drawn::new((80, 24), None, true);
        drawn.app.fullscreen = fullscreen;
        drawn.app.apply(Update::Upgrade(update_offer()));
        drawn.app.apply(Update::Switched {
            session_id: "s2".into(),
            kind: SwitchKind::Resumed,
            cwd: None,
        });
        assert!(matches!(drawn.app.prompt, Some(Prompt::Upgrade(_))));
        assert!(
            matches!(enter(&mut drawn), Outcome::Continue),
            "fullscreen={fullscreen}: Update now left before any snapshot arrived"
        );
        assert!(!drawn.app.update_requested);

        drawn
            .app
            .apply(Update::Snapshot(Box::new(switched_placeholder("s2"))));
        assert!(matches!(drawn.app.prompt, Some(Prompt::Upgrade(_))));
        assert!(
            matches!(enter(&mut drawn), Outcome::Continue),
            "fullscreen={fullscreen}: Update now left on the switch's empty projection"
        );
        assert!(!drawn.app.update_requested);
        let screen = drawn.app.frame((80, 24)).live.join("\n");
        assert!(
            screen.contains(t("Waiting for this Session's state after the switch.")),
            "fullscreen={fullscreen}: {screen}"
        );

        drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
            running: true,
            ..session_snapshot("main", vec![line_view("main", LineState::Main, Some(true))])
        })));
        assert!(matches!(drawn.app.prompt, Some(Prompt::Upgrade(_))));
        assert!(
            matches!(enter(&mut drawn), Outcome::Continue),
            "fullscreen={fullscreen}: Update now left while the Session was running"
        );
        assert!(!drawn.app.update_requested);
        let screen = drawn.app.frame((80, 24)).live.join("\n");
        assert!(
            screen.contains("Finish or stop the current work"),
            "fullscreen={fullscreen}: {screen}"
        );

        drawn.app.apply(Update::Snapshot(Box::new(session_snapshot(
            "main",
            vec![line_view("main", LineState::Main, Some(false))],
        ))));
        assert!(
            matches!(enter(&mut drawn), Outcome::Exit(0)),
            "fullscreen={fullscreen}: an idle Session did not let Update now leave"
        );
        assert!(drawn.app.update_requested);
    }
}

#[test]
pub(super) fn update_now_keeps_the_live_report_over_a_history_reply() {
    for fullscreen in [false, true] {
        let mut drawn = Drawn::new((80, 24), None, true);
        drawn.app.fullscreen = fullscreen;
        drawn.app.apply(Update::Upgrade(update_offer()));
        drawn.app.apply(Update::Switched {
            session_id: "s2".into(),
            kind: SwitchKind::Resumed,
            cwd: None,
        });
        let main = |running: Option<bool>| {
            session_snapshot("main", vec![line_view("main", LineState::Main, running)])
        };
        drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
            running: true,
            ..main(Some(true))
        })));
        assert!(
            matches!(enter(&mut drawn), Outcome::Continue),
            "fullscreen={fullscreen}: the daemon reported main running"
        );
        assert!(!drawn.app.update_requested);

        drawn
            .app
            .apply(Update::Snapshot(Box::new(main(Some(true)))));
        assert!(
            matches!(enter(&mut drawn), Outcome::Continue),
            "fullscreen={fullscreen}: a history reply released the busy line"
        );
        assert!(!drawn.app.update_requested);
        let screen = drawn.app.frame((80, 24)).live.join("\n");
        assert!(
            screen.contains("Finish or stop the current work"),
            "fullscreen={fullscreen}: {screen}"
        );

        drawn
            .app
            .apply(Update::Snapshot(Box::new(main(Some(false)))));
        assert!(
            matches!(enter(&mut drawn), Outcome::Exit(0)),
            "fullscreen={fullscreen}: the live idle report did not release Update now"
        );
        assert!(drawn.app.update_requested);
    }
}

#[test]
pub(super) fn update_now_waits_for_every_live_line() {
    for fullscreen in [false, true] {
        let mut drawn = Drawn::new((80, 24), None, true);
        drawn.app.fullscreen = fullscreen;
        drawn.app.apply(Update::Upgrade(update_offer()));
        drawn.app.apply(Update::Switched {
            session_id: "s2".into(),
            kind: SwitchKind::Resumed,
            cwd: None,
        });
        drawn.app.apply(Update::Snapshot(Box::new(session_snapshot(
            "main",
            vec![
                line_view("main", LineState::Main, Some(false)),
                line_view("b-1", LineState::Waiting, None),
            ],
        ))));
        assert!(
            matches!(enter(&mut drawn), Outcome::Continue),
            "fullscreen={fullscreen}: Update now left while a live line had not reported"
        );
        assert!(!drawn.app.update_requested);
        let screen = drawn.app.frame((80, 24)).live.join("\n");
        assert!(
            screen.contains(t("Waiting for this Session's state after the switch.")),
            "fullscreen={fullscreen}: {screen}"
        );

        drawn.app.apply(Update::Snapshot(Box::new(session_snapshot(
            "main",
            vec![
                line_view("main", LineState::Main, Some(false)),
                line_view("b-1", LineState::Working, Some(true)),
            ],
        ))));
        assert!(
            matches!(enter(&mut drawn), Outcome::Continue),
            "fullscreen={fullscreen}: Update now left while the child line was running"
        );
        assert!(!drawn.app.update_requested);
        let screen = drawn.app.frame((80, 24)).live.join("\n");
        assert!(
            screen.contains("Finish or stop the current work"),
            "fullscreen={fullscreen}: {screen}"
        );

        drawn.app.apply(Update::Snapshot(Box::new(session_snapshot(
            "main",
            vec![
                line_view("main", LineState::Main, Some(false)),
                line_view("b-1", LineState::Waiting, Some(false)),
            ],
        ))));
        assert!(
            matches!(enter(&mut drawn), Outcome::Exit(0)),
            "fullscreen={fullscreen}: every live line was idle and Update now stayed"
        );
        assert!(drawn.app.update_requested);
    }
}

#[test]
pub(super) fn update_now_waits_for_a_resume_in_flight() {
    for fullscreen in [false, true] {
        let mut home = Drawn::new((80, 24), None, true);
        home.app.fullscreen = fullscreen;
        home.app.apply(Update::Upgrade(update_offer()));
        assert!(
            matches!(enter(&mut home), Outcome::Exit(0)),
            "fullscreen={fullscreen}: Home no longer leaves at once"
        );
        assert!(home.app.update_requested);

        let mut startup = Drawn::new((80, 24), None, true);
        startup.app.fullscreen = fullscreen;
        startup.app.switches.begin(SwitchKind::Resumed);
        startup.app.apply(Update::Upgrade(update_offer()));
        assert!(
            matches!(enter(&mut startup), Outcome::Continue),
            "fullscreen={fullscreen}: Update now left before the resume resolved"
        );
        assert!(!startup.app.update_requested);
        let screen = startup.app.frame((80, 24)).live.join("\n");
        assert!(
            screen.contains(t("Waiting for the Session switch to finish.")),
            "fullscreen={fullscreen}: {screen}"
        );
        startup.app.apply(Update::Switched {
            session_id: "s2".into(),
            kind: SwitchKind::Resumed,
            cwd: None,
        });
        startup
            .app
            .apply(Update::Snapshot(Box::new(session_snapshot(
                "main",
                vec![line_view("main", LineState::Main, Some(false))],
            ))));
        assert!(
            matches!(enter(&mut startup), Outcome::Exit(0)),
            "fullscreen={fullscreen}: the resolved resume did not let Update now leave"
        );
        assert!(startup.app.update_requested);

        let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut drawn = Drawn::new((100, 30), None, true);
        drawn.app.fullscreen = fullscreen;
        drawn.app.host = Box::new(Recorder(sent.clone()));
        shown_at_rest(&mut drawn);
        pick_a_session_from_the_list(&mut drawn, &sent);
        assert!(
            matches!(enter(&mut drawn), Outcome::Continue),
            "fullscreen={fullscreen}: Update now left while the picked resume was in flight"
        );
        drawn.app.apply(Update::Switched {
            session_id: String::new(),
            kind: SwitchKind::Resumed,
            cwd: None,
        });
        assert!(matches!(drawn.app.prompt, Some(Prompt::Upgrade(_))));
        assert!(
            matches!(enter(&mut drawn), Outcome::Exit(0)),
            "fullscreen={fullscreen}: the refused resume did not let Update now leave on Home"
        );
        assert!(drawn.app.update_requested);
    }
}

#[test]
pub(super) fn update_now_leaves_a_settled_ended_line() {
    for fullscreen in [false, true] {
        let mut drawn = Drawn::new((80, 24), None, true);
        drawn.app.fullscreen = fullscreen;
        drawn.app.apply(Update::Upgrade(update_offer()));
        drawn.app.apply(Update::Switched {
            session_id: "s2".into(),
            kind: SwitchKind::Resumed,
            cwd: None,
        });
        drawn.app.apply(Update::Snapshot(Box::new(session_snapshot(
            "b-gone",
            vec![
                line_view("main", LineState::Main, Some(false)),
                line_view("b-gone", LineState::Ended, None),
            ],
        ))));
        assert!(
            matches!(enter(&mut drawn), Outcome::Exit(0)),
            "fullscreen={fullscreen}: the ended line held Update now"
        );
        assert!(drawn.app.update_requested);
    }
}

#[test]
pub(super) fn update_now_waits_without_trapping_the_user() {
    let offer = || crate::commands::update::Offer {
        current: "0.1.0-alpha.29".into(),
        version: "0.1.0-alpha.30".into(),
        manual: "dima update".into(),
        direct: true,
    };
    let mut drawn = Drawn::new((80, 24), None, true);
    drawn.app.apply(Update::Upgrade(offer()));
    drawn.app.apply(Update::Switched {
        session_id: "s2".into(),
        kind: SwitchKind::Resumed,
        cwd: None,
    });
    drawn.key(KeyCode::Tab);
    drawn.key(KeyCode::Enter);
    assert!(drawn.app.prompt.is_none(), "Skip closes the dialog");
    let skipped = tf("Skipped {version}.", &[("version", &offer().version)]);
    assert_eq!(
        drawn.app.notice.as_ref().map(|(text, _)| text.as_str()),
        Some(skipped.as_str())
    );
    assert!(!drawn.app.update_requested);

    drawn.app.apply(Update::Upgrade(offer()));
    assert!(matches!(drawn.app.prompt, Some(Prompt::Upgrade(_))));
    drawn.key(KeyCode::Esc);
    assert!(drawn.app.prompt.is_none(), "Esc closes the dialog");
    assert!(!drawn.app.update_requested);
}

#[test]
pub(super) fn a_switch_does_not_restore_the_previous_sessions_stashed_question() {
    let mut drawn = Drawn::new((100, 30), None, true);
    drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        questions: vec![questions()],
        ..ViewSnapshot::default()
    })));
    assert!(matches!(drawn.app.prompt, Some(Prompt::Ask(_))));
    drawn.app.run_command("export", "");
    assert!(matches!(drawn.app.prompt, Some(Prompt::Export(_))));
    drawn
        .app
        .apply(Update::Upgrade(crate::commands::update::Offer {
            current: "0.1.0-alpha.27".into(),
            version: "0.1.0-alpha.28".into(),
            manual: "dima update".into(),
            direct: true,
        }));
    drawn.app.apply(Update::Switched {
        session_id: "s2".into(),
        kind: SwitchKind::Resumed,
        cwd: None,
    });
    assert!(
        drawn.app.question_stash.is_none(),
        "the old Session's stashed question must not survive the switch"
    );
    assert!(
        matches!(drawn.app.prompt, Some(Prompt::Upgrade(_))),
        "the switch must put the update dialog back"
    );
    let screen = drawn.app.frame((100, 30)).live.join("\n");
    assert!(screen.contains(t("Update available")), "{screen}");
    assert!(!screen.contains("Which tall?"), "{screen}");
}

#[test]
pub(super) fn the_update_offer_survives_a_switch_in_the_other_orders() {
    let offer = || crate::commands::update::Offer {
        current: "0.1.0-alpha.27".into(),
        version: "0.1.0-alpha.28".into(),
        manual: "dima update".into(),
        direct: true,
    };
    let mut switched_first = Drawn::new((80, 24), None, true);
    switched_first.app.apply(Update::Switched {
        session_id: "s2".into(),
        kind: SwitchKind::Resumed,
        cwd: None,
    });
    switched_first.app.apply(Update::Upgrade(offer()));
    assert!(matches!(
        switched_first.app.prompt,
        Some(Prompt::Upgrade(_))
    ));
    let screen = switched_first.app.frame((80, 24)).live.join("\n");
    assert!(screen.contains(t("Update available")), "{screen}");

    let mut first_from_home = Drawn::new((80, 24), None, true);
    first_from_home.app.apply(Update::Upgrade(offer()));
    first_from_home.app.apply(Update::Switched {
        session_id: "s1".into(),
        kind: SwitchKind::New,
        cwd: None,
    });
    assert!(matches!(
        first_from_home.app.prompt,
        Some(Prompt::Upgrade(_))
    ));
    let screen = first_from_home.app.frame((80, 24)).live.join("\n");
    assert!(screen.contains(t("Update available")), "{screen}");
}

pub(super) fn pick_a_session_from_the_list(
    drawn: &mut Drawn,
    sent: &std::rc::Rc<std::cell::RefCell<Vec<Command>>>,
) {
    use crate::model::session::SessionItem;

    typed(&mut drawn.app, "/resume");
    drawn.key(KeyCode::Enter);
    let id = sent
        .borrow()
        .iter()
        .find_map(|command| match command {
            Command::ListSessions { id, .. } => Some(id.clone()),
            _ => None,
        })
        .expect("opening the list asks for its first page");
    drawn.app.apply(Update::Sessions {
        id,
        paged: true,
        result: Ok((
            vec![SessionItem {
                id: "s2".into(),
                title: Some("old session".into()),
                preview: None,
                cwd: "/work".into(),
                updated_at: u64::MAX,
                model: "p/m".into(),
                origin: None,
                closed: false,
            }],
            None,
        )),
    });
    drawn.app.apply(Update::Upgrade(update_offer()));
    assert!(
        matches!(drawn.app.prompt, Some(Prompt::Sessions(_))),
        "the list keeps the screen while it is open"
    );
    drawn.key(KeyCode::Enter);
    assert!(matches!(sent.borrow().last(), Some(Command::Resume(id)) if id == "s2"));
    assert!(
        matches!(drawn.app.prompt, Some(Prompt::Upgrade(_))),
        "closing the list reopens the offer"
    );
}

pub(super) fn shown_at_rest(drawn: &mut Drawn) {
    drawn.app.apply(Update::Switched {
        session_id: "s1".into(),
        kind: SwitchKind::Resumed,
        cwd: None,
    });
    drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        focus: "main".into(),
        lines: vec![line_view("main", LineState::Main, Some(false))],
        ended: Some((1, crate::model::view::TurnEnd::Completed)),
        ..ViewSnapshot::default()
    })));
}

#[test]
pub(super) fn a_refused_terminal_copy_shows_the_failure_and_keeps_the_session_open() {
    let mut drawn = Drawn::new((100, 30), None, true);
    shown_at_rest(&mut drawn);
    let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    drawn.app.host = Box::new(Recorder(sent.clone()));
    for ch in "/copy".chars() {
        drawn.key(KeyCode::Char(ch));
    }
    drawn.key(KeyCode::Enter);
    assert!(
        matches!(sent.borrow().last(), Some(Command::Copy { line, session: Origin::Session(id) }) if line == "main" && id == "s1")
    );
    drawn.app.apply(Update::CopyToTerminal("# Source\n".into()));
    drawn
        .app
        .write_terminal_requests(|_| Err(std::io::ErrorKind::BrokenPipe.into()))
        .unwrap();
    drawn.draw();
    assert!(
        drawn
            .transcript()
            .contains("Could not copy: clipboard unavailable.")
    );
    assert!(
        !drawn
            .transcript()
            .contains("Copy request sent to terminal.")
    );
}

#[test]
pub(super) fn update_now_waits_for_a_fork_in_flight() {
    for fullscreen in [false, true] {
        let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut drawn = Drawn::new((100, 30), None, true);
        drawn.app.fullscreen = fullscreen;
        drawn.app.host = Box::new(Recorder(sent.clone()));
        shown_at_rest(&mut drawn);
        drawn.app.run_command("fork", "");
        assert!(matches!(drawn.app.prompt, Some(Prompt::Fork(_))));
        drawn.key(KeyCode::Char('y'));
        assert!(
            matches!(sent.borrow().last(), Some(Command::Fork { .. })),
            "fullscreen={fullscreen}: the confirmed fork is sent"
        );

        drawn.app.apply(Update::Upgrade(update_offer()));
        assert!(matches!(drawn.app.prompt, Some(Prompt::Upgrade(_))));
        assert!(
            matches!(enter(&mut drawn), Outcome::Continue),
            "fullscreen={fullscreen}: Update now left while the fork was in flight"
        );
        assert!(!drawn.app.update_requested);

        drawn.app.apply(Update::ForkFailed);
        assert!(
            matches!(enter(&mut drawn), Outcome::Exit(0)),
            "fullscreen={fullscreen}: the shown Session stayed idle after the fork failed"
        );
        assert!(drawn.app.update_requested);

        let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut forked = Drawn::new((100, 30), None, true);
        forked.app.fullscreen = fullscreen;
        forked.app.host = Box::new(Recorder(sent.clone()));
        shown_at_rest(&mut forked);
        forked.app.run_command("fork", "");
        forked.key(KeyCode::Char('y'));
        forked.app.apply(Update::Upgrade(update_offer()));
        assert!(matches!(enter(&mut forked), Outcome::Continue));
        forked.app.apply(Update::Switched {
            session_id: "s2".into(),
            kind: SwitchKind::Forked,
            cwd: None,
        });
        assert!(
            matches!(enter(&mut forked), Outcome::Continue),
            "fullscreen={fullscreen}: Update now left before the forked Session reported"
        );
        forked.app.apply(Update::Snapshot(Box::new(session_snapshot(
            "main",
            vec![line_view("main", LineState::Main, Some(false))],
        ))));
        assert!(
            matches!(enter(&mut forked), Outcome::Exit(0)),
            "fullscreen={fullscreen}: the forked Session reported idle"
        );
        assert!(forked.app.update_requested);
    }
}

#[test]
pub(super) fn update_now_waits_for_a_second_fork_after_the_first_fails() {
    for fullscreen in [false, true] {
        let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut drawn = Drawn::new((100, 30), None, true);
        drawn.app.fullscreen = fullscreen;
        drawn.app.host = Box::new(Recorder(sent.clone()));
        shown_at_rest(&mut drawn);
        for _ in 0..2 {
            drawn.app.run_command("fork", "");
            assert!(matches!(drawn.app.prompt, Some(Prompt::Fork(_))));
            drawn.key(KeyCode::Char('y'));
            assert!(
                matches!(sent.borrow().last(), Some(Command::Fork { .. })),
                "fullscreen={fullscreen}: the confirmed fork is sent"
            );
        }

        drawn.app.apply(Update::Upgrade(update_offer()));
        assert!(
            matches!(enter(&mut drawn), Outcome::Continue),
            "fullscreen={fullscreen}: Update now left while a fork was in flight"
        );

        drawn.app.apply(Update::ForkFailed);
        assert!(
            matches!(enter(&mut drawn), Outcome::Continue),
            "fullscreen={fullscreen}: the first fork's failure released the second"
        );
        assert!(!drawn.app.update_requested);

        drawn.app.apply(Update::Switched {
            session_id: "s2".into(),
            kind: SwitchKind::Forked,
            cwd: None,
        });
        drawn.app.apply(Update::Snapshot(Box::new(session_snapshot(
            "main",
            vec![line_view("main", LineState::Main, Some(false))],
        ))));
        assert!(
            matches!(enter(&mut drawn), Outcome::Exit(0)),
            "fullscreen={fullscreen}: the second fork ended in an idle Session"
        );
        assert!(drawn.app.update_requested);
    }
}

#[test]
pub(super) fn update_now_waits_for_a_delete_of_the_shown_session() {
    use crate::model::session::SessionItem;

    let row = |id: &str| SessionItem {
        id: id.into(),
        title: Some(id.into()),
        preview: None,
        cwd: "/work".into(),
        updated_at: u64::MAX,
        model: "p/m".into(),
        origin: None,
        closed: false,
    };
    let open_list = |drawn: &mut Drawn, sent: &std::rc::Rc<std::cell::RefCell<Vec<Command>>>| {
        typed(&mut drawn.app, "/resume");
        drawn.key(KeyCode::Enter);
        let id = sent
            .borrow()
            .iter()
            .rev()
            .find_map(|command| match command {
                Command::ListSessions { id, .. } => Some(id.clone()),
                _ => None,
            })
            .expect("opening the list asks for its first page");
        drawn.app.apply(Update::Sessions {
            id,
            paged: true,
            result: Ok((vec![row("s1"), row("s2")], None)),
        });
    };
    let delete = |drawn: &mut Drawn| {
        drawn.app.handle(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('x'),
            Modifiers::CTRL,
        )));
        drawn.key(KeyCode::Enter);
    };

    for fullscreen in [false, true] {
        let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut drawn = Drawn::new((100, 30), None, true);
        drawn.app.fullscreen = fullscreen;
        drawn.app.host = Box::new(Recorder(sent.clone()));
        shown_at_rest(&mut drawn);
        open_list(&mut drawn, &sent);
        delete(&mut drawn);
        assert!(
            matches!(
                sent.borrow().last(),
                Some(Command::DeleteSession { session_id, .. }) if session_id == "s1"
            ),
            "fullscreen={fullscreen}: the shown Session's delete is sent"
        );

        drawn.app.apply(Update::Upgrade(update_offer()));
        assert!(
            matches!(drawn.app.prompt, Some(Prompt::Sessions(_))),
            "the picker holds the screen while the delete is in flight"
        );
        drawn.key(KeyCode::Esc);
        assert!(matches!(drawn.app.prompt, Some(Prompt::Upgrade(_))));
        assert!(
            matches!(enter(&mut drawn), Outcome::Continue),
            "fullscreen={fullscreen}: Update now left while the delete was in flight"
        );
        assert!(!drawn.app.update_requested);

        drawn.app.apply(Update::Deleted(DeleteReply {
            session_id: "s1".into(),
            name: "s1".into(),
            outcome: DeleteOutcome::Failed("the store is locked".into()),
        }));
        assert!(
            matches!(enter(&mut drawn), Outcome::Exit(0)),
            "fullscreen={fullscreen}: the shown Session stayed idle after the delete failed"
        );
        assert!(drawn.app.update_requested);

        let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut other = Drawn::new((100, 30), None, true);
        other.app.fullscreen = fullscreen;
        other.app.host = Box::new(Recorder(sent.clone()));
        shown_at_rest(&mut other);
        open_list(&mut other, &sent);
        other.key(KeyCode::Down);
        delete(&mut other);
        assert!(
            matches!(
                sent.borrow().last(),
                Some(Command::DeleteSession { session_id, .. }) if session_id == "s2"
            ),
            "fullscreen={fullscreen}: the other Session's delete is sent"
        );
        other.app.apply(Update::Upgrade(update_offer()));
        other.key(KeyCode::Esc);
        assert!(
            matches!(enter(&mut other), Outcome::Exit(0)),
            "fullscreen={fullscreen}: deleting another Session held Update now"
        );
    }
}

#[test]
pub(super) fn update_now_waits_for_new_sent_from_home_until_its_completion() {
    for fullscreen in [false, true] {
        use crate::model::session::SessionItem;

        let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut drawn = Drawn::new((100, 30), None, true);
        drawn.app.fullscreen = fullscreen;
        drawn.app.host = Box::new(Recorder(sent.clone()));

        typed(&mut drawn.app, "/resume");
        drawn.key(KeyCode::Enter);
        let id = sent
            .borrow()
            .iter()
            .find_map(|command| match command {
                Command::ListSessions { id, .. } => Some(id.clone()),
                _ => None,
            })
            .expect("opening the list asks for its first page");
        drawn.app.apply(Update::Sessions {
            id,
            paged: true,
            result: Ok((
                vec![SessionItem {
                    id: "s2".into(),
                    title: Some("resumed session".into()),
                    preview: None,
                    cwd: "/work".into(),
                    updated_at: u64::MAX,
                    model: "p/m".into(),
                    origin: None,
                    closed: false,
                }],
                None,
            )),
        });
        drawn.key(KeyCode::Enter);
        assert!(matches!(sent.borrow().last(), Some(Command::Resume(id)) if id == "s2"));
        assert!(drawn.app.session_id.is_empty(), "Home is still shown");

        drawn.app.run_command("new", "");
        assert!(matches!(sent.borrow().last(), Some(Command::NewSession)));

        drawn.app.apply(Update::Switched {
            session_id: "s2".into(),
            kind: SwitchKind::Resumed,
            cwd: None,
        });
        assert!(
            drawn.app.switches.any(),
            "fullscreen={fullscreen}: the resume ended the queued /new"
        );
        drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
            session_id: "s2".into(),
            focus: "main".into(),
            lines: vec![line_view("main", LineState::Main, Some(false))],
            ..ViewSnapshot::default()
        })));

        drawn.app.apply(Update::Upgrade(update_offer()));
        assert!(matches!(drawn.app.prompt, Some(Prompt::Upgrade(_))));
        assert!(
            matches!(enter(&mut drawn), Outcome::Continue),
            "fullscreen={fullscreen}: Update now left before /new ended"
        );
        assert!(!drawn.app.update_requested);

        drawn.app.apply(Update::Switched {
            session_id: String::new(),
            kind: SwitchKind::New,
            cwd: None,
        });
        assert!(
            drawn.app.session_id.is_empty(),
            "the /new came back to Home"
        );
        assert!(matches!(drawn.app.prompt, Some(Prompt::Upgrade(_))));
        assert!(
            drawn.app.switches.any(),
            "fullscreen={fullscreen}: the Home switch ended /new before its completion"
        );
        assert!(
            matches!(enter(&mut drawn), Outcome::Continue),
            "fullscreen={fullscreen}: Update now left before NewSessionDone"
        );

        drawn.app.apply(Update::NewSessionDone);
        assert!(!drawn.app.switches.any());
        assert!(
            matches!(enter(&mut drawn), Outcome::Exit(0)),
            "fullscreen={fullscreen}: Home did not let Update now leave"
        );
        assert!(drawn.app.update_requested);
        assert!(
            drawn.app.session_id.is_empty(),
            "fullscreen={fullscreen}: the restart target is not Home"
        );
    }
}

#[test]
pub(super) fn update_now_waits_for_new_from_a_session_and_from_home() {
    for fullscreen in [false, true] {
        let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut drawn = Drawn::new((100, 30), None, true);
        drawn.app.fullscreen = fullscreen;
        drawn.app.host = Box::new(Recorder(sent.clone()));
        shown_at_rest(&mut drawn);
        drawn.app.run_command("new", "");
        assert!(matches!(sent.borrow().last(), Some(Command::NewSession)));

        drawn.app.apply(Update::Upgrade(update_offer()));
        assert!(
            matches!(enter(&mut drawn), Outcome::Continue),
            "fullscreen={fullscreen}: Update now left while /new was in flight"
        );
        assert!(!drawn.app.update_requested);

        drawn.app.apply(Update::Switched {
            session_id: String::new(),
            kind: SwitchKind::New,
            cwd: None,
        });
        assert!(matches!(drawn.app.prompt, Some(Prompt::Upgrade(_))));
        assert!(
            matches!(enter(&mut drawn), Outcome::Continue),
            "fullscreen={fullscreen}: the Home switch ended /new before the host did"
        );
        assert!(!drawn.app.update_requested);
        drawn.app.apply(Update::NewSessionDone);
        assert!(
            matches!(enter(&mut drawn), Outcome::Exit(0)),
            "fullscreen={fullscreen}: Home did not let Update now leave"
        );
        assert!(drawn.app.update_requested);

        let mut home = Drawn::new((100, 30), None, true);
        home.app.fullscreen = fullscreen;
        home.app.run_command("new", "");
        home.app.apply(Update::Upgrade(update_offer()));
        assert!(
            matches!(enter(&mut home), Outcome::Continue),
            "fullscreen={fullscreen}: Update now left before the Home /new ended"
        );
        assert!(!home.app.update_requested);

        home.app.apply(Update::NewSessionDone);
        assert!(
            matches!(enter(&mut home), Outcome::Exit(0)),
            "fullscreen={fullscreen}: /new on Home held Update now"
        );
        assert!(home.app.update_requested);
    }
}

#[test]
pub(super) fn short_composers_keep_the_caret_and_the_complete_draft() {
    for fullscreen in [false, true] {
        let mut drawn = Drawn::new((80, 24), None, true);
        drawn.app.fullscreen = fullscreen;
        let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        drawn.app.host = Box::new(Recorder(sent.clone()));
        let caret_row = |drawn: &mut Drawn| -> String {
            let frame = drawn.app.frame(drawn.size);
            let bytes = if fullscreen {
                FullScreen::new(drawn.size, true).render(
                    &frame,
                    drawn.size,
                    &drawn.app.palette,
                    &drawn.app,
                )
            } else {
                Screen::new(drawn.size, true).render(&frame, drawn.size)
            };
            let mut emu = crate::ui::render::testterm::Emu::new(80, 24);
            emu.feed(&bytes);
            emu.row(emu.cy).replace('\0', "")
        };
        for locale in [i18n::Locale::En, i18n::Locale::ZhCn] {
            i18n::set(locale);
            let caret = caret_row(&mut drawn);
            let inside = caret
                .split('│')
                .nth(1)
                .map(str::trim)
                .map(|text| text.trim_start_matches('›').trim().to_owned())
                .unwrap_or_default();
            let placeholder = inside
                .trim_prefix(drawn.app.composer.text())
                .trim()
                .to_owned();
            assert!(
                !placeholder.is_empty(),
                "{locale:?} fullscreen={fullscreen}: the composer's row holds no \
                 placeholder: {caret:?}"
            );
            typed(&mut drawn.app, "ask");
            let caret = caret_row(&mut drawn);
            assert!(
                caret.contains("ask") && !caret.contains(&placeholder),
                "{locale:?} fullscreen={fullscreen}: typing replaces the placeholder: \
                 {caret:?}"
            );
            drawn.app.composer.clear();
        }
        i18n::set(i18n::Locale::En);
        typed(&mut drawn.app, "first line");
        drawn.app.handle(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('j'),
            Modifiers::CTRL,
        )));
        typed(&mut drawn.app, "second line");
        assert_eq!(drawn.app.composer.text(), "first line\nsecond line");
        assert!(
            sent.borrow().is_empty(),
            "newline must not submit the draft"
        );
        assert!(
            !drawn
                .app
                .frame(drawn.size)
                .live
                .join("\n")
                .contains(t(COMPOSER_PLACEHOLDER)),
            "the draft replaces the placeholder"
        );
        let draft = (0..12)
            .map(|n| format!("line {n:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        drawn.app.composer.set_draft(&draft);
        for (size, up, expected) in [
            ((80, 24), 0, "line 11"),
            ((32, 8), 0, "line 11"),
            ((32, 8), 11, "line 00"),
            ((40, 10), 0, "line 00"),
            ((80, 24), 0, "line 00"),
        ] {
            drawn.size = size;
            for _ in 0..up {
                drawn
                    .app
                    .handle(InputEvent::Key(KeyEvent::new(KeyCode::Up, Modifiers::NONE)));
            }
            let frame = drawn.app.frame(size);
            let bytes = if fullscreen {
                FullScreen::new(size, true).render(&frame, size, &drawn.app.palette, &drawn.app)
            } else {
                Screen::new(size, true).render(&frame, size)
            };
            let mut emu = crate::ui::render::testterm::Emu::new(size.0 as usize, size.1 as usize);
            emu.feed(&bytes);
            assert!(emu.cursor_visible);
            assert!(
                emu.row(emu.cy).contains(expected),
                "{size:?} fullscreen={fullscreen}: {:?}",
                emu.rows_text()
            );
        }
        drawn.key(KeyCode::Enter);
        assert!(
            matches!(sent.borrow().last(), Some(Command::Submit { text, .. }) if text == &draft)
        );
    }
}

#[test]
pub(super) fn caret_stays_in_the_composer_of_a_short_terminal_with_a_pending_tail() {
    let size = (80, 5);
    let mut drawn = Drawn::new(size, None, true);
    show(&mut drawn, vec![message(true)]);
    let live = drawn.app.frame(size).live.len();
    assert!(
        live > size.1 as usize,
        "the live region must be taller than the terminal: {live} rows"
    );
    let rows = drawn.emu.rows_text();
    let caret = rows.get(drawn.emu.cy).map_or("", String::as_str);
    assert!(
        caret.contains(t(COMPOSER_PLACEHOLDER)),
        "caret on {caret:?} of {rows:?}"
    );
}

#[cfg(windows)]
#[test]
pub(super) fn composer_shows_conventional_windows_workspace_paths() {
    use std::path::{Component, Prefix};

    let home = tempfile::tempdir().unwrap();
    let canonical = home.path().canonicalize().unwrap();
    let cwd = canonical.to_str().unwrap();
    let local = match canonical.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::VerbatimDisk(_) => cwd[4..].to_owned(),
            Prefix::VerbatimUNC(..) => format!(r"\\{}", &cwd[8..]),
            _ => cwd.to_owned(),
        },
        _ => cwd.to_owned(),
    };
    let theme = test_theme();
    for (cwd, expected) in [
        (cwd, local.as_str()),
        (r"\\?\d:\项目\code", r"d:\项目\code"),
        (
            r"\\?\UNC\localhost\dim-test-nonexistent-share\project",
            r"\\localhost\dim-test-nonexistent-share\project",
        ),
        (
            r"\\?\Volume{00000000-0000-0000-0000-000000000000}\project",
            r"\\?\Volume{00000000-0000-0000-0000-000000000000}\project",
        ),
    ] {
        let mut app = App::new(
            Box::new(Idle),
            MarkdownRenderer::new(&theme),
            theme.palette.clone(),
            home.path().to_path_buf(),
            cwd.to_owned(),
        );
        for fullscreen in [false, true] {
            app.fullscreen = fullscreen;
            let frame = app.frame(((width_of(expected) + 80) as u16, 30));
            let border = frame.live.iter().rfind(|row| row.contains('╰')).unwrap();
            let border = crate::ui::render::panel::strip_escapes(border);
            assert!(border.contains(&format!("─ {expected} ─")), "{border:?}");
        }
    }
}

#[test]
pub(super) fn composer_tracks_git_switches_in_repositories_and_worktrees() {
    let root = tempfile::tempdir().unwrap();
    let theme = test_theme();
    let launch = root.path().to_string_lossy().into_owned();
    for fullscreen in [false, true] {
        let mut app = App::new(
            Box::new(Idle),
            MarkdownRenderer::new(&theme),
            theme.palette.clone(),
            root.path().join("home"),
            launch.clone(),
        );
        app.fullscreen = fullscreen;
        let frame = app.frame((160, 30));
        let cwd = crate::ui::tilde(&launch);
        let row = frame
            .live
            .iter()
            .find(|row| row.contains(&cwd))
            .expect("the composer names the workspace it was given, not the process's");
        assert!(
            !row.contains(&format!("{cwd} (")),
            "a workspace without Git must show only its path: {row}"
        );
    }
    let repo = root.path().join("repo");
    let linked = root.path().join("linked");
    std::fs::create_dir(&repo).unwrap();
    let git = |cwd: &std::path::Path, args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(cwd)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&repo, &["init", "-q", "-b", "original"]);
    git(
        &repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "Initial",
        ],
    );
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "linked-original",
            linked.to_str().unwrap(),
        ],
    );
    let nested = repo.join("nested");
    std::fs::create_dir(&nested).unwrap();
    let mut apps = Vec::new();
    for (cwd, expected) in [(&nested, "original"), (&linked, "linked-original")] {
        for fullscreen in [false, true] {
            let mut app = App::new(
                Box::new(Idle),
                MarkdownRenderer::new(&theme),
                theme.palette.clone(),
                root.path().join("home"),
                launch.clone(),
            );
            app.fullscreen = fullscreen;
            app.apply(Update::Switched {
                session_id: "s1".into(),
                kind: SwitchKind::Resumed,
                cwd: Some(cwd.to_string_lossy().into_owned()),
            });
            assert!(
                app.frame((160, 30))
                    .live
                    .iter()
                    .any(|row| row.contains(&format!("({expected})"))),
                "{cwd:?} must name {expected}"
            );
            apps.push(app);
        }
    }
    let check = |app: &mut App, expected: &str| {
        app.git_checked = Instant::now();
        assert!(!app.tick(), "a Git switch must wait for the next check");
        app.git_checked -= GIT_BRANCH_POLL;
        assert!(app.tick(), "a Git switch must request a repaint");
        let frame = app.frame((160, 30));
        let mut emu = crate::ui::render::testterm::Emu::new(160, 30);
        let bytes = if app.fullscreen {
            FullScreen::new((160, 30), true).render(&frame, (160, 30), &app.palette, app)
        } else {
            Screen::new((160, 30), true).render(&frame, (160, 30))
        };
        emu.feed(&bytes);
        assert!(
            emu.rows_text()
                .iter()
                .any(|row| row.contains(&format!("({expected})"))),
            "the composer must show the shown workspace's {expected}: {:?}",
            emu.rows_text()
        );
    };
    git(&repo, &["switch", "-q", "-c", "feature/updated"]);
    for app in apps.iter_mut().take(2) {
        check(app, "feature/updated");
    }
    git(&linked, &["switch", "-q", "-c", "linked-updated"]);
    for app in apps.iter_mut().skip(2) {
        check(app, "linked-updated");
    }
    git(&repo, &["switch", "-q", "--detach"]);
    for app in apps.iter_mut().take(2) {
        check(app, "HEAD");
    }
    for (index, app) in apps.iter_mut().enumerate() {
        let last = if index < 2 { "HEAD" } else { "linked-updated" };
        app.git_checked -= GIT_BRANCH_POLL;
        assert!(!app.tick(), "an unchanged HEAD must not request a repaint");
        let head = app.git_head.clone().unwrap();
        let saved = std::fs::read(&head).unwrap();
        std::fs::remove_file(&head).unwrap();
        for missing in [true, false] {
            if !missing {
                std::fs::write(&head, "").unwrap();
            }
            app.git_checked -= GIT_BRANCH_POLL;
            assert!(!app.tick(), "a failed HEAD read must not request a repaint");
            assert!(
                app.frame((160, 30))
                    .live
                    .iter()
                    .any(|row| row.contains(&format!("({last})"))),
                "a missing or empty HEAD must preserve the last branch label {last}"
            );
        }
        std::fs::write(&head, saved).unwrap();
    }
}

#[test]
pub(super) fn a_running_turn_in_a_worktree_keeps_the_workspace_label_at_eighty_columns() {
    use crate::ui::render::panel::visible_width;

    i18n::set(i18n::Locale::En);
    let root = tempfile::tempdir().unwrap();
    let theme = test_theme();
    let workspace = "~/Projects/repo/dim.worktrees/T-4440f2";
    let branch = "rex-team/T-4440f2";
    let mut app = App::new(
        Box::new(Idle),
        MarkdownRenderer::new(&theme),
        theme.palette.clone(),
        root.path().join("home"),
        "/tmp/T-4440f2".into(),
    );
    app.workspace = workspace.to_owned();
    app.branch = Some(branch.to_owned());
    app.fullscreen = true;
    app.snapshot = Some(ViewSnapshot {
        session_id: "s1".into(),
        running: true,
        focus: "main".into(),
        ..ViewSnapshot::default()
    });
    app.run_started = Some(Instant::now() - Duration::from_secs(1));
    let border = |app: &mut App, cols| {
        let size = (cols, 30);
        let frame = app.frame(size);
        let row = frame
            .live
            .iter()
            .rev()
            .find(|row| row.contains('╰'))
            .cloned()
            .unwrap_or_default();
        let mut screen = FullScreen::new(size, true);
        let bytes = screen.render(&frame, size, &app.palette, app);
        let mut emu = crate::ui::render::testterm::Emu::new(cols as usize, 30);
        emu.feed(&bytes);
        let painted = emu
            .rows_text()
            .iter()
            .rev()
            .find(|row| row.contains('╰'))
            .cloned()
            .unwrap_or_default();
        (row, painted)
    };
    for cols in [80u16, 100, 120, 160] {
        let (row, painted) = border(&mut app, cols);
        for text in [&row, &painted] {
            assert_eq!(
                visible_width(text),
                usize::from(cols) - 2,
                "{cols}: the border must keep its width: {text:?}"
            );
        }
    }
    let (row, _) = border(&mut app, 80);
    assert!(
        row.contains(&format!("orktrees/T-4440f2 ({branch})")),
        "80: the path's tail and the branch must survive: {row:?}"
    );
    assert!(
        !row.contains(workspace),
        "80: the whole path must not fit beside this dock: {row:?}"
    );
    i18n::set(i18n::Locale::ZhCn);
    let (zh, _) = border(&mut app, 80);
    i18n::set(i18n::Locale::En);
    let (en, _) = border(&mut app, 80);
    assert!(
        visible_width(&zh) == visible_width(&en),
        "both docks must fill the same border: {zh:?} / {en:?}"
    );
    let kept = |dock: &str| dock.rsplit('…').next().unwrap_or_default().to_owned();
    assert!(
        kept(&zh).len() > kept(&en).len() && kept(&zh).ends_with(&kept(&en)),
        "the narrower dock keeps more of the path: {zh:?} / {en:?}"
    );
    app.branch = Some("rex-team/T-4440f2-and-a-much-longer-name-too-long-to-fit".into());
    let (row, _) = border(&mut app, 80);
    assert!(
        row.contains("worktrees/T-4440f2") && !row.contains("(rex-team"),
        "80: the branch gives way when its tail is too short: {row:?}"
    );
}

#[test]
pub(super) fn the_label_names_the_sessions_workspace_and_the_badge_shares_its_budget() {
    use crate::ui::render::panel::{strip_escapes, visible_width};

    let root = tempfile::tempdir().unwrap();
    let theme = test_theme();
    let mut app = App::new(
        Box::new(Idle),
        MarkdownRenderer::new(&theme),
        theme.palette.clone(),
        root.path().to_path_buf(),
        "/tmp/the-launch-directory".into(),
    );
    app.workspace = "~/Projects/repo/dim.worktrees/T-4440f2".into();
    app.branch = Some("rex-team/T-4440f2".into());
    app.fullscreen = false;
    let bottom = |app: &mut App, cols| {
        let frame = app.frame((cols, 30));
        let rows: Vec<String> = frame.live.iter().map(|row| strip_escapes(row)).collect();
        rows.iter()
            .rev()
            .find(|row| row.contains('╰'))
            .cloned()
            .unwrap_or_default()
    };
    let row = bottom(&mut app, 160);
    assert!(
        row.contains("~/Projects/repo/dim.worktrees/T-4440f2 (rex-team/T-4440f2)"),
        "the label follows the Session's workspace: {row:?}"
    );
    assert!(
        !row.contains("the-launch-directory"),
        "the process's directory must not reach the border: {row:?}"
    );

    let mut snapshot = app.snapshot.clone().unwrap_or_default();
    snapshot.unread_lines.insert("b-7c".into());
    app.snapshot = Some(snapshot);
    for cols in [160u16, 80, 40, 24] {
        let row = bottom(&mut app, cols);
        let width = visible_width(&row);
        assert_eq!(width, usize::from(cols) - 2, "{cols}: {row:?}");
        assert!(
            row.contains("╰") && row.contains("╯"),
            "{cols}: the border stays closed: {row:?}"
        );
    }
    let row = bottom(&mut app, 160);
    assert!(row.contains("Unread (1)"), "{row:?}");
    assert!(
        row.contains("T-4440f2"),
        "the place keeps its tail: {row:?}"
    );
}

#[test]
pub(super) fn a_session_attached_elsewhere_moves_the_border_but_not_the_mention_base() {
    use crate::ui::render::panel::{strip_escapes, visible_width};

    let root = tempfile::tempdir().unwrap();
    let git = |cwd: &std::path::Path, args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(cwd)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    const LONG: &str = "a-checkout-longer-than-the-narrow-titles-tail-can-hold";
    let launch = root.path().join(LONG).join("A");
    let other = root.path().join("B");
    for (path, branch) in [(&launch, "launch-line"), (&other, "session-line")] {
        std::fs::create_dir_all(path).unwrap();
        git(path, &["init", "-q", "-b", branch]);
        git(
            path,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "Initial",
            ],
        );
    }
    let launch_workspace = crate::ui::tilde(&launch.to_string_lossy());
    let session_workspace = crate::ui::tilde(&other.to_string_lossy());
    std::fs::write(launch.join("launch-note.txt"), "").unwrap();
    std::fs::write(other.join("session-note.txt"), "").unwrap();
    let theme = test_theme();
    let mut app = App::new(
        Box::new(Idle),
        MarkdownRenderer::new(&theme),
        theme.palette.clone(),
        root.path().join("home"),
        launch.to_string_lossy().into_owned(),
    );
    let border = |app: &mut App, cols: u16| {
        let frame = app.frame((cols, 30));
        let rows: Vec<String> = frame.live.iter().map(|row| strip_escapes(row)).collect();
        let row = rows
            .iter()
            .rev()
            .find(|row| row.contains('╰'))
            .cloned()
            .unwrap_or_default();
        assert_eq!(
            visible_width(&row),
            usize::from(cols) - 2,
            "{cols}: the border keeps its width: {row:?}"
        );
        row
    };
    let picker = |app: &mut App, cols: u16| -> (String, Vec<String>) {
        let names = ["launch-note.txt", "session-note.txt"];
        typed(app, "@note");
        let _ = app.frame((cols, 30));
        let started = Instant::now();
        while app.composer.mention_searching() {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "the `@` walk did not finish"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let frame = app.frame((cols, 30));
        let rows: Vec<String> = frame.live.iter().map(|row| strip_escapes(row)).collect();
        app.composer.clear();
        let title = rows
            .iter()
            .find(|row| row.contains("Files"))
            .cloned()
            .expect("the picker draws its title");
        let offered = names
            .iter()
            .filter(|name| rows.iter().any(|row| row.contains(*name)))
            .map(|name| (*name).to_owned())
            .collect();
        (title, offered)
    };

    let row = border(&mut app, 160);
    assert!(
        row.contains(&format!("{launch_workspace} (launch-line)")),
        "Home names the launch workspace: {row:?}"
    );
    let (title, offered) = picker(&mut app, 160);
    assert_eq!(
        offered,
        ["launch-note.txt"],
        "Home offers the launch workspace's files"
    );
    assert!(
        title.contains("Files") && !title.contains(&launch_workspace),
        "Home's border already names the base: {title:?}"
    );

    app.apply(Update::Switched {
        session_id: "s-b".into(),
        kind: SwitchKind::Resumed,
        cwd: Some(other.to_string_lossy().into_owned()),
    });
    app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s-b".into(),
        focus: "main".into(),
        ..ViewSnapshot::default()
    })));
    let row = border(&mut app, 160);
    assert!(
        row.contains(&format!("{session_workspace} (session-line)")),
        "the border names the Session's workspace and its branch: {row:?}"
    );
    assert!(
        !row.contains(&launch_workspace),
        "the launch workspace must not stand in for it: {row:?}"
    );
    let (title, offered) = picker(&mut app, 160);
    assert_eq!(
        offered,
        ["launch-note.txt"],
        "the mention picker keeps the local `--cwd` while the border names the Session's workspace"
    );
    assert!(
        title.contains(&format!("Files · {launch_workspace}")),
        "the picker names the base the border no longer does: {title:?}"
    );
    assert!(
        !title.contains(&session_workspace),
        "the picker names the base, not the border's workspace: {title:?}"
    );
    const NARROW: u16 = 80;
    use std::path::MAIN_SEPARATOR;
    let (narrow, _) = picker(&mut app, NARROW);
    let named = narrow
        .split("Files · ")
        .nth(1)
        .unwrap_or_default()
        .split("esc close")
        .next()
        .unwrap_or_default()
        .trim_end();
    assert!(
        named.starts_with('…'),
        "a narrow title cuts the path's front: {narrow:?}"
    );
    assert!(
        named.ends_with(&format!("{MAIN_SEPARATOR}A")),
        "a narrow title keeps the checkout it ends in: {narrow:?}"
    );
    assert!(
        !narrow.contains(LONG),
        "a narrow title keeps the tail, not the whole path: {narrow:?}"
    );

    let spelled = format!("{}{MAIN_SEPARATOR}", launch.to_string_lossy());
    app.apply(Update::Switched {
        session_id: "s-a".into(),
        kind: SwitchKind::Resumed,
        cwd: Some(spelled),
    });
    let row = border(&mut app, 160);
    assert!(
        row.contains(&launch_workspace) && row.contains("(launch-line)"),
        "the border names that base and its branch: {row:?}"
    );
    let (title, offered) = picker(&mut app, 160);
    assert_eq!(
        offered,
        ["launch-note.txt"],
        "the picker keeps the launch workspace's files"
    );
    assert!(
        !title.contains(&launch_workspace),
        "the same directory in another spelling is not another base: {title:?}"
    );

    app.apply(Update::Switched {
        session_id: String::new(),
        kind: SwitchKind::New,
        cwd: None,
    });
    let row = border(&mut app, 160);
    assert!(
        row.contains(&format!("{launch_workspace} (launch-line)")),
        "Home moves the border back to the launch workspace: {row:?}"
    );
    let (title, offered) = picker(&mut app, 160);
    assert_eq!(
        offered,
        ["launch-note.txt"],
        "Home keeps the mention picker on the launch workspace"
    );
    assert!(
        !title.contains(&launch_workspace),
        "Home's border names the base again, so the picker drops it: {title:?}"
    );
}

#[test]
pub(super) fn the_workspace_label_steps_down_in_four_forms_in_the_border() {
    use crate::ui::render::panel::{strip_escapes, visible_width};

    const BORDER: usize = 9;
    const TAIL: usize = 8;

    let root = tempfile::tempdir().unwrap();
    let repository = |name: &str, branch: &str| {
        let path = root.path().join(name);
        std::fs::create_dir(&path).unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(&path)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-q", "-b", branch]);
        git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "Initial",
        ]);
        path.to_string_lossy().into_owned()
    };

    let theme = test_theme();
    let mut app = App::new(
        Box::new(Idle),
        MarkdownRenderer::new(&theme),
        theme.palette.clone(),
        root.path().join("home"),
        root.path().join("launch").to_string_lossy().into_owned(),
    );
    let label_row = |app: &mut App, cells: usize| {
        let cols = (cells + BORDER) as u16;
        let frame = app.frame((cols, 30));
        let rows: Vec<String> = frame.live.iter().map(|row| strip_escapes(row)).collect();
        let row = rows
            .iter()
            .rev()
            .find(|row| row.contains('╰'))
            .cloned()
            .unwrap_or_default();
        assert_eq!(
            visible_width(&row),
            usize::from(cols) - 2,
            "{cols}: the border keeps its width whatever the label: {row:?}"
        );
        row
    };
    let label = |app: &mut App, cells: usize| {
        let row = label_row(app, cells);
        let label = row
            .split("─ ")
            .nth(1)
            .and_then(|rest| rest.split(" ─").next())
            .unwrap_or_default()
            .to_owned();
        assert!(
            visible_width(&label) <= cells,
            "{cells}: the label stays inside its cells: {label:?}"
        );
        label
    };
    let attach = |app: &mut App, id: &str, cwd: &str| {
        app.apply(Update::Switched {
            session_id: id.into(),
            kind: SwitchKind::Resumed,
            cwd: Some(cwd.into()),
        });
    };

    let checkout = root.path().join("checkout").to_string_lossy().into_owned();
    let branch = format!(
        "team/{}",
        "x".repeat(width_of(&crate::ui::tilde(&checkout)))
    );
    let path = repository("checkout", &branch);
    let shown = crate::ui::tilde(&path);
    let suffix = format!(" ({branch})");
    let whole = format!("{shown}{suffix}");
    assert!(
        width_of(&suffix) + TAIL > width_of(&shown),
        "this repository shows the path-alone rung"
    );
    attach(&mut app, "s-a", &path);

    assert_eq!(label(&mut app, width_of(&whole)), whole);
    let cut = label(&mut app, width_of(&whole) - 1);
    assert!(cut.ends_with(&suffix), "the branch stays: {cut:?}");
    assert!(cut.starts_with('…'), "the cut is marked: {cut:?}");
    let tail = label(&mut app, width_of(&suffix) + TAIL);
    assert!(
        tail.ends_with(&suffix),
        "an eight-cell tail keeps it: {tail:?}"
    );
    let without = label(&mut app, width_of(&suffix) + TAIL - 1);
    assert!(
        !without.contains(&branch),
        "the branch gives way: {without:?}"
    );
    assert_eq!(
        label(&mut app, width_of(&shown)),
        shown,
        "the whole path stays when the branch gives way"
    );
    let cut = label(&mut app, width_of(&shown) - 1);
    assert!(
        cut.starts_with('…') && cut != shown,
        "the path is cut: {cut:?}"
    );
    assert_eq!(label(&mut app, 1), "\u{2026}");
    assert!(label(&mut app, 0).is_empty());

    let ascii = repository("ascii", "main");
    let cjk = repository("项目", "main");
    assert!(
        width_of(&cjk) > cjk.chars().count(),
        "{cjk:?} must spend two cells on a character"
    );
    let tail_of = |app: &mut App, path: &str| {
        attach(app, "s-b", path);
        let tail = label(app, width_of(" (main)") + TAIL);
        assert!(tail.ends_with(" (main)"), "{tail:?}");
        tail
    };
    let ascii_tail = tail_of(&mut app, &ascii);
    let cjk_tail = tail_of(&mut app, &cjk);
    assert_eq!(
        width_of(&ascii_tail),
        width_of(&cjk_tail),
        "both tails spend the same cells: {ascii_tail:?} / {cjk_tail:?}"
    );
    assert!(
        cjk_tail.chars().count() < ascii_tail.chars().count(),
        "the CJK tail holds fewer characters at the same width: \
         {cjk_tail:?} / {ascii_tail:?}"
    );
    assert!(
        cjk_tail.starts_with('…'),
        "the CJK tail is cut, not dropped: {cjk_tail:?}"
    );
}

#[test]
pub(super) fn a_shown_line_keeps_its_forms_in_the_border_and_comes_before_the_workspace() {
    use crate::ui::render::panel::{strip_escapes, visible_width};

    let home = tempfile::tempdir().unwrap();
    let theme = test_theme();
    let mut app = App::new(
        Box::new(Idle),
        MarkdownRenderer::new(&theme),
        theme.palette.clone(),
        home.path().to_path_buf(),
        "/w".into(),
    );
    app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        focus: "b-7c".into(),
        lines: vec![LineView {
            id: "main".into(),
            parent: None,
            title: None,
            purpose: String::new(),
            state: LineState::Main,
            running: Some(false),
            branch_point: None,
            cut: None,
        }],
        ..ViewSnapshot::default()
    })));
    let border = |app: &mut App, cols: u16| {
        let frame = app.frame((cols, 30));
        let rows: Vec<String> = frame.live.iter().map(|row| strip_escapes(row)).collect();
        let row = rows
            .iter()
            .rev()
            .find(|row| row.contains('╰'))
            .cloned()
            .unwrap_or_default();
        assert_eq!(
            visible_width(&row),
            usize::from(cols) - 2,
            "{cols}: the border keeps its width: {row:?}"
        );
        row
    };
    let row = border(&mut app, 20);
    assert!(row.contains("/w · ⑂ b-7c"), "{row:?}");
    let row = border(&mut app, 19);
    assert!(
        row.contains("⑂ b-7c") && !row.contains("/w"),
        "a column short, the line keeps itself and the path gives way: {row:?}"
    );
    let row = border(&mut app, 15);
    assert!(
        row.contains("⑂ b-7c") && !row.contains("/w"),
        "the `⑂` form survives to its own width: {row:?}"
    );
    let row = border(&mut app, 14);
    assert!(
        !row.contains('⑂'),
        "below the line's own form the border drops it: {row:?}"
    );
}

#[test]
pub(super) fn pending_clipboard_allows_file_selection_but_waits_before_submission() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("first.txt"), "").unwrap();
    std::fs::write(home.path().join("second.txt"), "").unwrap();
    let theme = test_theme();
    let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let mut app = App::new(
        Box::new(Recorder(sent.clone())),
        MarkdownRenderer::new(&theme),
        theme.palette.clone(),
        home.path().to_path_buf(),
        home.path().to_string_lossy().into_owned(),
    );
    typed(&mut app, "@first");
    let started = Instant::now();
    while !app
        .frame((80, 24))
        .live
        .iter()
        .any(|row| row.contains("@first.txt"))
    {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "file picker did not populate"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.composer.text(), "@first.txt ");

    let (send, receive) = std::sync::mpsc::channel();
    app.clipboard = Some(ClipboardRead::Native(receive));
    typed(&mut app, "compare with @second");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.composer.text(), "@first.txt compare with @second.txt ");
    assert!(sent.borrow().is_empty(), "file selection must not submit");

    press(&mut app, KeyCode::Enter);
    assert!(
        sent.borrow().is_empty(),
        "submission waits for clipboard data"
    );
    typed(&mut app, "@missing");
    press(&mut app, KeyCode::Enter);
    assert!(
        sent.borrow().is_empty(),
        "an empty picker must not bypass the clipboard wait"
    );
    for _ in 0.."@missing".len() {
        press(&mut app, KeyCode::Backspace);
    }
    send.send(Ok(crate::media::clipboard::Source::Text(
        " appended".into(),
    )))
    .unwrap();
    app.tick();
    let expected = app.composer.expanded_text().trim().to_owned();
    assert!(expected.ends_with(" appended"));
    press(&mut app, KeyCode::Enter);
    assert!(
        matches!(sent.borrow().as_slice(), [Command::SubmitDraft { parts, submission_id, .. }]
            if parts == &[DraftPart::Text(expected)] && app.sent_files[submission_id].len() == 2)
    );
}

#[test]
pub(super) fn a_termux_keyboard_toggle_uses_the_frame_path() {
    assert!(termux_height_only(80, (80, 20), true));
    assert!(!termux_height_only(80, (100, 20), true));
    assert!(!termux_height_only(80, (80, 20), false));
}

#[test]
pub(super) fn legacy_tool_preferences_survive_until_the_three_state_setting_is_saved() {
    for (legacy, initial, changed) in [
        (false, "collapsed", "summary"),
        (true, "expanded", "collapsed"),
    ] {
        let mut drawn = Drawn::new((100, 40), None, true);
        assert_eq!(
            crate::ui::config::write(drawn._home.path(), LEGACY_TOOL_DETAILS_KEY, legacy.into()),
            None
        );
        for expected in [initial, changed] {
            let theme = test_theme();
            drawn.app = App::new(
                Box::new(Idle),
                MarkdownRenderer::new(&theme),
                theme.palette,
                drawn._home.path().to_path_buf(),
                "/work".into(),
            );
            drawn.app.open_settings(Setting::ToolDetails);
            let frame = drawn.app.frame(drawn.size);
            let settings = crate::ui::render::panel::strip_escapes(&frame.live.join("\n"));
            assert!(
                settings
                    .lines()
                    .any(|line| line.contains("Tool details") && line.contains(expected)),
                "{settings}"
            );
            if expected == initial {
                press(&mut drawn.app, KeyCode::Right);
                assert_eq!(
                    crate::ui::config::read(drawn._home.path(), TOOL_DETAILS_KEY),
                    Some(changed.into())
                );
            }
        }
    }
}

pub(super) fn test_theme() -> Theme {
    use crate::ui::theme::{Appearance, ColorMode};
    Theme::system(ColorMode::TrueColor, Appearance::Dark, None)
}

#[test]
pub(super) fn a_thought_grows_as_it_runs_and_settles_no_shorter() {
    let theme = test_theme();
    let markdown = MarkdownRenderer::new(&theme);
    let p = &theme.palette;
    let short = "A short thought.";
    let long = (1..=12)
        .map(|n| format!("Paragraph {n} of the thought."))
        .collect::<Vec<_>>()
        .join("\n\n");
    assert_eq!(live_thinking(short, true, 60, p, &markdown).len(), 3);
    assert_eq!(
        settled_thinking(short, Some(1000), true, 60, p, &markdown).len(),
        3
    );
    let cjk = "先看**结构**：模块、尺寸，以及集成测试。\n\n再看生成的架构图（crates.mmd），确认依赖方向是否正确……然后读功能清单。";
    for text in [long.as_str(), cjk] {
        let mut last = 0;
        for end in (0..=text.len()).filter(|end| text.is_char_boundary(*end)) {
            let rows = live_thinking(&text[..end], true, 24, p, &markdown).len();
            assert!(rows >= last, "shrank at {end}: {rows} < {last}");
            assert!(rows <= 2 + THINKING_ROWS, "{end}");
            last = rows;
        }
    }
    for text in [short, long.as_str()] {
        let live = live_thinking(text, true, 60, p, &markdown);
        let settled = settled_thinking(text, Some(1000), true, 60, p, &markdown);
        assert!(settled.len() >= live.len(), "{text:?}");

        let live = live_thinking(text, false, 60, p, &markdown);
        let settled = settled_thinking(text, Some(1000), false, 60, p, &markdown);
        assert_eq!(live.len(), 1, "{text:?}");
        assert_eq!(settled.len(), 1, "{text:?}");
    }
    let row = live_thinking("Inspect the caller.", false, 40, p, &markdown).remove(0);
    assert!(row.contains("Inspect the caller."), "{row:?}");
}

pub(super) struct Idle;

impl SessionPort for Idle {
    fn send(&self, _: Command) {}
    fn drain(&self) -> Vec<Update> {
        Vec::new()
    }
    fn shutdown(self: Box<Self>) {}
}

pub(super) fn background_task(id: &str, label: &str) -> crate::model::view::TaskView {
    crate::model::view::TaskView {
        id: id.into(),
        branch_id: "main".into(),
        kind: crate::model::view::TaskKind::Command(TaskTarget {
            branch_id: "main".into(),
            task_id: id.into(),
        }),
        label: label.into(),
        command: Some(label.into()),
        agent: None,
        agent_id: None,
        started_at: 0,
        dispatch: None,
        finished: None,
    }
}

pub(super) fn finished(
    mut task: crate::model::view::TaskView,
    outcome: TaskOutcome,
) -> crate::model::view::TaskView {
    task.finished = Some(crate::model::view::TaskFinish {
        at: 1,
        status: match outcome {
            TaskOutcome::Completed => "Completed",
            TaskOutcome::Failed => "Failed",
            TaskOutcome::Stopped => "Cancelled",
        },
        outcome,
        replayed: false,
        text: String::new(),
        exit_code: None,
    });
    task
}

pub(super) fn replayed(
    mut task: crate::model::view::TaskView,
    outcome: TaskOutcome,
) -> crate::model::view::TaskView {
    task = finished(task, outcome);
    if let Some(finish) = &mut task.finished {
        finish.replayed = true;
    }
    task
}

#[test]
pub(super) fn composer_activity_counts_categories_without_filtering_the_task_list() {
    use crate::model::view::MemberTarget;
    use crate::ui::render::panel::strip_escapes;
    use crate::ui::terminal::{MouseEvent, MouseKind};

    let (mut app, _home) = status_app("local", "fixture-model", None);
    let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    app.host = Box::new(Recorder(sent.clone()));
    let mut member = background_task("member", "Waiting for a member");
    member.kind = TaskKind::Member(MemberTarget::Starting);
    app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        running: true,
        tasks: vec![
            background_task("build", "Build workspace"),
            member,
            finished(
                background_task("old", "Old command"),
                TaskOutcome::Completed,
            ),
            background_task("lint", "Check formatting"),
        ],
        active_loops: LoopCount::Known(1),
        ..ViewSnapshot::default()
    })));
    app.composer.set_draft("keep this draft");
    let size = (90, 32);
    let key = |code| InputEvent::Key(KeyEvent::new(code, Modifiers::NONE));
    let chips = "⠋ 2 tasks · ⠋ 1 subagent · ↻ 1 loop";
    for fullscreen in [false, true] {
        app.fullscreen = fullscreen;
        let frame = app.frame(size);
        assert_eq!(strip_escapes(&frame.live[frame.anchor]).trim(), chips);
        assert!(strip_escapes(&frame.live[frame.anchor + 1]).contains('╭'));
        if !fullscreen {
            assert!(frame.activity_chips.is_empty());
            app.run_command("tasks", "");
            let frame = app.frame(size);
            assert!(frame.overlay.is_none());
            let rows = frame.live.join("\n");
            assert!(rows.find("Background tasks").unwrap() < rows.find("keep this draft").unwrap());
            app.handle_input(key(KeyCode::Esc));
            continue;
        }

        let mut screen = FullScreen::new(size, true);
        let mut emu = crate::ui::render::testterm::Emu::new(size.0 as usize, size.1 as usize);
        emu.feed(&screen.render(&frame, size, &app.palette, &app));
        let rows = emu.rows_text();
        let (y, row) = rows
            .iter()
            .enumerate()
            .find(|(_, row)| row.contains(chips))
            .unwrap();
        let cell = |text: &str| display_width(&row[..row.find(text).unwrap()]) as u16;
        let press = |column| MouseEvent {
            column,
            row: y as u16,
            kind: MouseKind::Press,
        };
        let release = |column| MouseEvent {
            kind: MouseKind::Release,
            ..press(column)
        };
        let dot = cell("·");
        screen.mouse(press(dot), &app);
        assert_eq!(screen.mouse(release(dot), &app), MouseOutcome::Ignored);
        let label = cell("1 subagent");
        screen.mouse(press(label), &app);
        assert_eq!(
            screen.mouse(release(label + 1), &app),
            MouseOutcome::Ignored
        );
        screen.mouse(press(label), &app);
        assert_eq!(
            screen.mouse(release(label), &app),
            MouseOutcome::Activity(ActivityChip::Subagents)
        );
        screen.mouse(press(label), &app);
        assert!(screen.resize((size.0 - 1, size.1)));
        assert_eq!(screen.mouse(release(label), &app), MouseOutcome::Ignored);

        app.open_tasks(Some(ActivityChip::Subagents));
        let panel = app.frame(size).overlay.unwrap().rows.join("\n");
        assert!(
            panel.contains("Build workspace") && panel.contains("Old command"),
            "{panel}"
        );
        app.handle_input(key(KeyCode::Char('x')));
        assert!(
            app.notice
                .as_ref()
                .is_some_and(|(text, _)| { text.contains("no member Session to stop yet") })
        );
        assert!(!sent.borrow().iter().any(|command| matches!(
            command,
            Command::StopTask { .. } | Command::StopMember { .. }
        )));
        app.handle_input(key(KeyCode::Esc));
        assert_eq!(app.composer.text(), "keep this draft");

        let tight = app.frame((20, 20));
        assert_eq!(strip_escapes(&tight.live[tight.anchor]).trim(), "⠋ 2 tasks");
        assert_eq!(tight.activity_chips.len(), 1);
        app.open_tasks(Some(ActivityChip::Tasks));
        app.handle_input(key(KeyCode::Char('x')));
        assert!(sent.borrow().iter().any(|command| {
            matches!(command, Command::StopTask { target, .. } if target.task_id == "build")
        }));
    }
}
