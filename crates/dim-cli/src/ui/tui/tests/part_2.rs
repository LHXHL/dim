use super::*;

#[test]
fn fullscreen_wheel_moves_the_dialog_selection_one_item_at_a_time() {
    use crate::ui::terminal::{MouseEvent, MouseKind};

    let (mut app, _home) = status_app("local", "fixture-model", None);
    app.fullscreen = true;
    app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        tasks: ["first", "second", "third", "fourth"]
            .map(|name| {
                let mut task = finished(background_task(name, name), TaskOutcome::Completed);
                task.finished.as_mut().unwrap().text = format!("output-{name}");
                task
            })
            .into(),
        ..ViewSnapshot::default()
    })));
    app.run_command("tasks", "");
    let size = (90, 32);
    let mut screen = FullScreen::new(size, true);
    screen.render(&app.frame(size), size, &app.palette, &app);
    for (kind, expected) in [
        (MouseKind::WheelDown, "second"),
        (MouseKind::WheelUp, "first"),
    ] {
        let event = MouseEvent {
            kind,
            column: 1,
            row: 2,
        };
        let MouseOutcome::Overlay(rows) = screen.mouse(event, &app) else {
            panic!("the dialog owns the wheel");
        };
        app.scroll_overlay(rows);
        app.handle(InputEvent::Key(KeyEvent::new(
            KeyCode::Enter,
            Modifiers::NONE,
        )));
        let text = app.frame(size).overlay.unwrap().rows.join("\n");
        assert!(text.contains(&format!("output-{expected}")), "{text}");
        app.handle(InputEvent::Key(KeyEvent::new(
            KeyCode::Esc,
            Modifiers::NONE,
        )));
    }
}

#[test]
pub(super) fn fullscreen_list_clicks_keep_the_pointed_identity_across_redraws() {
    use crate::ui::terminal::{MouseEvent, MouseKind};

    for size in [(42, 20), (100, 32)] {
        for replacement in [false, true] {
            for target in ["first", "last", "wide tail"] {
                let (mut app, _home) = status_app("local", "fixture-model", None);
                app.fullscreen = true;
                let snapshot = |id: &str| {
                    let mut pointed =
                        finished(background_task(id, "定位 Pointed"), TaskOutcome::Completed);
                    pointed.finished.as_mut().unwrap().text = "POINTED-OUTPUT".into();
                    Update::Snapshot(Box::new(ViewSnapshot {
                        session_id: "s1".into(),
                        tasks: vec![background_task("first", "First command"), pointed],
                        ..ViewSnapshot::default()
                    }))
                };
                app.apply(snapshot("pointed"));
                app.run_command("tasks", "");
                let mut screen = FullScreen::new(size, true);
                let mut emu =
                    crate::ui::render::testterm::Emu::new(size.0 as usize, size.1 as usize);
                emu.feed(&screen.render(&app.frame(size), size, &app.palette, &app));
                let rows: Vec<_> = emu
                    .rows_text()
                    .iter()
                    .map(|row| row.replace('\0', ""))
                    .collect();
                let (row, text) = rows
                    .iter()
                    .enumerate()
                    .find(|(_, row)| row.contains("Pointed"))
                    .unwrap();
                let border = text.rfind('│').unwrap();
                let left = text.find('│').unwrap() + '│'.len_utf8();
                let body = &text[left..border];
                let first = display_width(&text[..border]) - display_width(body.trim_start());
                let padding = display_width(text[..border].trim_end());
                let column = match target {
                    "first" => first,
                    "last" => padding - 1,
                    _ => display_width(&text[..text.find("定位").unwrap()]) + 1,
                };
                let event = |kind| MouseEvent {
                    column: column as u16,
                    row: row as u16,
                    kind,
                };
                let right = display_width(&text[..border]);
                assert!(padding < right, "the pointed row has right-side padding");
                for blank in [first - 1, padding, right - 1] {
                    let blank_event = |kind| MouseEvent {
                        column: blank as u16,
                        ..event(kind)
                    };
                    screen.mouse(blank_event(MouseKind::Press), &app);
                    assert_eq!(
                        screen.mouse(blank_event(MouseKind::Release), &app),
                        MouseOutcome::Ignored,
                        "padding on the same selectable row must not open it"
                    );
                    screen.mouse(event(MouseKind::Press), &app);
                    assert_eq!(
                        screen.mouse(blank_event(MouseKind::Release), &app),
                        MouseOutcome::Ignored,
                        "releasing over padding must cancel a content press"
                    );
                    screen.mouse(blank_event(MouseKind::Press), &app);
                    assert_eq!(
                        screen.mouse(event(MouseKind::Release), &app),
                        MouseOutcome::Ignored,
                        "pressing padding must not arm a content release"
                    );
                }
                screen.mouse(event(MouseKind::Press), &app);
                app.apply(snapshot(if replacement {
                    "replacement"
                } else {
                    "pointed"
                }));
                emu.feed(&screen.render(&app.frame(size), size, &app.palette, &app));
                let released = screen.mouse(event(MouseKind::Release), &app);
                if replacement {
                    assert_eq!(
                        released,
                        MouseOutcome::Ignored,
                        "same label, different task"
                    );
                    assert!(emu.rows_text().join("\n").contains("Background tasks"));
                    screen.mouse(event(MouseKind::Press), &app);
                }
                let picked = if replacement {
                    screen.mouse(event(MouseKind::Release), &app)
                } else {
                    released
                };
                let MouseOutcome::OverlayPick { row, id } = picked else {
                    panic!(
                        "{target} at {column} in {size:?}, replacement={replacement}: \
                         a valid press/release must open the pointed row: {picked:?}; {text:?}"
                    );
                };
                app.pick_overlay(row, &id);
                let frame = app.frame(size);
                let text = frame.overlay.unwrap().rows.join("\n");
                assert!(text.contains("POINTED-OUTPUT"), "{text}");
                assert!(!text.contains("Background tasks"), "{text}");
            }
        }
    }
}

#[test]
pub(super) fn empty_composer_enter_opens_tasks_only_for_unfinished_work() {
    let (mut app, _home) = status_app("local", "fixture-model", None);
    let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    app.host = Box::new(Recorder(sent.clone()));
    let mut member = background_task("member", "Review workspace");
    member.kind = TaskKind::Member(crate::model::view::MemberTarget::Starting);
    let size = (90, 32);
    for fullscreen in [false, true] {
        app.fullscreen = fullscreen;
        for (tasks, loops, opens) in [
            (
                vec![background_task("build", "Build workspace")],
                LoopCount::Hidden,
                true,
            ),
            (vec![member.clone()], LoopCount::Hidden, true),
            (vec![], LoopCount::Known(1), false),
            (
                vec![finished(
                    background_task("old", "Old command"),
                    TaskOutcome::Completed,
                )],
                LoopCount::Hidden,
                false,
            ),
        ] {
            app.apply(Update::Snapshot(Box::new(ViewSnapshot {
                session_id: "s1".into(),
                tasks,
                active_loops: loops,
                ..ViewSnapshot::default()
            })));
            press(&mut app, KeyCode::Enter);
            let frame = app.frame(size);
            let rows = frame
                .overlay
                .as_ref()
                .map_or(&frame.live, |overlay| &overlay.rows);
            assert_eq!(rows.join("\n").contains("Background tasks"), opens);
            if opens {
                press(&mut app, KeyCode::Esc);
            }
        }
    }
    assert!(
        !sent
            .borrow()
            .iter()
            .any(|command| matches!(command, Command::Submit { .. }))
    );
}

#[test]
pub(super) fn each_background_task_is_reported_ended_once() {
    use crate::ui::notify::Event;
    let theme = test_theme();
    let home = tempfile::tempdir().unwrap();
    let build = |notify: bool| {
        let mut app = App::new(
            Box::new(Idle),
            MarkdownRenderer::new(&theme),
            theme.palette.clone(),
            home.path().to_path_buf(),
            "/work".into(),
        );
        app.notify = notify;
        app
    };
    let snapshot = |tasks: Vec<crate::model::view::TaskView>| {
        Update::Snapshot(Box::new(ViewSnapshot {
            session_id: "s1".into(),
            tasks,
            ..ViewSnapshot::default()
        }))
    };
    let mut app = build(true);
    app.apply(snapshot(vec![background_task("t1", "cargo build")]));
    assert!(app.notifications.is_empty());

    let ended = vec![finished(
        background_task("t1", "cargo build"),
        TaskOutcome::Failed,
    )];
    app.apply(snapshot(ended.clone()));
    assert_eq!(
        app.notifications,
        vec![Event::BackgroundFinished {
            label: "cargo build".into(),
            outcome: TaskOutcome::Failed,
        }]
    );

    app.notifications.clear();
    app.apply(snapshot(ended));
    assert!(app.notifications.is_empty(), "{:?}", app.notifications);

    let mut quiet = build(false);
    quiet.apply(snapshot(vec![background_task("t2", "cargo test")]));
    quiet.apply(snapshot(vec![finished(
        background_task("t2", "cargo test"),
        TaskOutcome::Completed,
    )]));
    assert!(quiet.notifications.is_empty(), "the switch is respected");
}

#[test]
pub(super) fn a_replayed_end_is_history_and_a_live_one_is_news() {
    use crate::ui::notify::Event;
    let theme = test_theme();
    let home = tempfile::tempdir().unwrap();
    let mut app = App::new(
        Box::new(Idle),
        MarkdownRenderer::new(&theme),
        theme.palette.clone(),
        home.path().to_path_buf(),
        "/work".into(),
    );
    let snapshot = |tasks: Vec<crate::model::view::TaskView>| {
        Update::Snapshot(Box::new(ViewSnapshot {
            session_id: "s1".into(),
            tasks,
            ..ViewSnapshot::default()
        }))
    };

    app.apply(snapshot(Vec::new()));
    assert!(app.notifications.is_empty());

    app.apply(snapshot(vec![replayed(
        background_task("t1", "already done"),
        TaskOutcome::Completed,
    )]));
    assert!(
        app.notifications.is_empty(),
        "a restored end is history: {:?}",
        app.notifications
    );

    app.apply(snapshot(vec![
        replayed(
            background_task("t1", "already done"),
            TaskOutcome::Completed,
        ),
        finished(background_task("t2", "live now"), TaskOutcome::Stopped),
    ]));
    assert_eq!(
        app.notifications,
        vec![Event::BackgroundFinished {
            label: "live now".into(),
            outcome: TaskOutcome::Stopped,
        }],
        "a stop the live stream carried is one notification"
    );
}

#[test]
pub(super) fn returning_to_a_session_reports_none_of_its_ended_tasks_again() {
    use crate::model::session::SwitchKind;
    use crate::ui::notify::Event;
    let theme = test_theme();
    let home = tempfile::tempdir().unwrap();
    let mut app = App::new(
        Box::new(Idle),
        MarkdownRenderer::new(&theme),
        theme.palette.clone(),
        home.path().to_path_buf(),
        "/work".into(),
    );
    let snapshot = |session: &str, tasks| {
        Update::Snapshot(Box::new(ViewSnapshot {
            session_id: session.into(),
            tasks,
            ..ViewSnapshot::default()
        }))
    };
    let ended = replayed(background_task("t1", "cargo build"), TaskOutcome::Completed);

    app.apply(snapshot("s1", vec![background_task("t1", "cargo build")]));
    app.apply(snapshot(
        "s1",
        vec![finished(
            background_task("t1", "cargo build"),
            TaskOutcome::Completed,
        )],
    ));
    assert_eq!(
        app.notifications,
        vec![Event::BackgroundFinished {
            label: "cargo build".into(),
            outcome: TaskOutcome::Completed,
        }]
    );

    app.notifications.clear();
    app.apply(Update::Switched {
        session_id: "s2".into(),
        kind: SwitchKind::Resumed,
        cwd: None,
    });
    app.apply(snapshot(
        "s2",
        vec![replayed(
            background_task("u1", "cargo test"),
            TaskOutcome::Completed,
        )],
    ));
    assert!(
        app.notifications.is_empty(),
        "another Session's history is not news: {:?}",
        app.notifications
    );

    app.apply(Update::Switched {
        session_id: "s1".into(),
        kind: SwitchKind::Resumed,
        cwd: None,
    });
    app.apply(snapshot("s1", vec![ended.clone()]));
    assert!(
        app.notifications.is_empty(),
        "coming back replays its ends instead of reporting them: {:?}",
        app.notifications
    );

    app.apply(snapshot(
        "s1",
        vec![
            ended,
            finished(background_task("t2", "cargo run"), TaskOutcome::Failed),
        ],
    ));
    assert_eq!(
        app.notifications,
        vec![Event::BackgroundFinished {
            label: "cargo run".into(),
            outcome: TaskOutcome::Failed,
        }],
        "a task that ends after the return still reports"
    );
}

pub(super) struct Recorder(pub(super) std::rc::Rc<std::cell::RefCell<Vec<Command>>>);

pub(super) fn status_app(
    provider: &str,
    model: &str,
    effort: Option<&str>,
) -> (App, tempfile::TempDir) {
    let theme = test_theme();
    let home = tempfile::tempdir().unwrap();
    let mut app = App::new(
        Box::new(Idle),
        MarkdownRenderer::new(&theme),
        theme.palette.clone(),
        home.path().to_path_buf(),
        "/private/tmp/dima-probe".into(),
    );
    app.apply(Update::Ready(Configuration {
        catalog_provider_id: None,
        provider_id: provider.into(),
        model_id: model.into(),
        model_preferences: effort.map(|effort| dim_agent_types::ModelPreferences {
            reasoning_effort: Some(effort.into()),
            ..Default::default()
        }),
        capability_snapshot: None,
        auto_compact_window: None,
        auto_compact_window_explicit: false,
    }));
    (app, home)
}

pub(super) fn composer_chrome(app: &mut App, cols: u16) -> (String, String, String) {
    use crate::ui::render::panel::strip_escapes;
    let rows: Vec<String> = app
        .frame((cols, 24))
        .live
        .iter()
        .map(|row| strip_escapes(row))
        .collect();
    let top = rows
        .iter()
        .find(|row| row.contains('╭'))
        .cloned()
        .expect("composer top border");
    let bottom = rows
        .iter()
        .rev()
        .find(|row| row.contains('╰'))
        .cloned()
        .expect("composer bottom border");
    let footer = rows.last().cloned().expect("footer line");
    (top, bottom, footer)
}

#[test]
pub(super) fn a_replaced_composer_still_shows_the_disconnect_and_keyboard_notices_once() {
    use crate::ui::render::panel::strip_escapes;
    const DISCONNECT: &str = "Disconnected · draft kept";
    const RESUME: &str = "Disconnected; draft kept. Exit and resume this Session.";
    const INTERRUPT: &str = "Interrupt requested; Ctrl+C again to exit";
    const CTRL_C_AGAIN: &str = "Press Ctrl+C again to exit";

    pub(super) fn visible(app: &mut App, fullscreen: bool, text: &str) -> usize {
        app.fullscreen = fullscreen;
        app.frame((100, 24))
            .live
            .iter()
            .map(|row| strip_escapes(row))
            .filter(|row| row.contains(text))
            .count()
    }
    pub(super) fn approval_app(fullscreen: bool) -> (App, tempfile::TempDir) {
        let (mut app, home) = status_app("local", "fixture-model", Some("high"));
        app.fullscreen = fullscreen;
        app.apply(Update::Snapshot(Box::new(ViewSnapshot {
            session_id: "s1".into(),
            approvals: vec![crate::model::view::ApprovalView {
                member: None,
                request_id: "r1".into(),
                branch_id: "main".into(),
                reason: "shell command".into(),
                tool_name: "exec".into(),
                tool_input: serde_json::Value::Null,
                env: None,
                grant: None,
                always: None,
            }],
            ..ViewSnapshot::default()
        })));
        assert!(
            matches!(app.prompt, Some(Prompt::Permission(_))),
            "the approval snapshot opens its permission panel"
        );
        (app, home)
    }

    for fullscreen in [false, true] {
        let (mut app, _home) = approval_app(fullscreen);
        app.apply(Update::Failed("daemon disconnected".into()));
        assert!(matches!(app.prompt, Some(Prompt::Permission(_))));
        assert_eq!(
            visible(&mut app, fullscreen, DISCONNECT),
            1,
            "a disconnect shows once beside an open approval (fullscreen: {fullscreen})"
        );

        press(&mut app, KeyCode::Enter);
        assert_eq!(
            visible(&mut app, fullscreen, RESUME),
            1,
            "Enter over a stale panel shows its notice once (fullscreen: {fullscreen})"
        );
        assert_eq!(visible(&mut app, fullscreen, DISCONNECT), 0);
    }

    for fullscreen in [false, true] {
        let (mut app, _home) = approval_app(fullscreen);
        let _ = app.handle(InputEvent::Key(crate::ui::terminal::KeyEvent::new(
            KeyCode::Char('c'),
            Modifiers::CTRL,
        )));
        let expected = if fullscreen { CTRL_C_AGAIN } else { INTERRUPT };
        assert_eq!(
            visible(&mut app, fullscreen, expected),
            1,
            "Ctrl+C over a replaced panel shows its notice once (fullscreen: {fullscreen})"
        );
    }
}

#[test]
pub(super) fn a_replaced_composer_keeps_a_narrow_notice_whole() {
    use crate::ui::render::panel::strip_escapes;
    const DISCONNECT: &str = "Disconnected · draft kept";
    const RESUME: &str = "Disconnected; draft kept. Exit and resume this Session.";
    pub(super) fn rows(app: &mut App, fullscreen: bool, cols: u16) -> Vec<String> {
        app.fullscreen = fullscreen;
        app.frame((cols, 24))
            .live
            .iter()
            .map(|row| strip_escapes(row).trim().to_owned())
            .collect()
    }
    for fullscreen in [false, true] {
        let (mut app, _home) = status_app("local", "fixture-model", Some("high"));
        app.apply(Update::Snapshot(Box::new(ViewSnapshot {
            session_id: "s1".into(),
            approvals: vec![crate::model::view::ApprovalView {
                member: None,
                request_id: "r1".into(),
                branch_id: "main".into(),
                reason: "shell command".into(),
                tool_name: "exec".into(),
                tool_input: serde_json::Value::Null,
                env: None,
                grant: None,
                always: None,
            }],
            ..ViewSnapshot::default()
        })));
        app.apply(Update::Failed("daemon disconnected".into()));
        let shown = rows(&mut app, fullscreen, 100);
        assert_eq!(
            shown.iter().filter(|row| row.contains(DISCONNECT)).count(),
            1,
            "fullscreen: {fullscreen}"
        );

        press(&mut app, KeyCode::Enter);
        let narrow = rows(&mut app, fullscreen, 32);
        let flat = narrow.join(" ");
        assert!(
            flat.contains(RESUME),
            "the 32-column notice keeps its whole text (fullscreen: {fullscreen}):\n{}",
            narrow.join("\n")
        );
    }
}

#[test]
pub(super) fn reconnecting_keeps_draft_and_reconnected_distinguishes_instance_identity() {
    use crate::ui::render::panel::strip_escapes;
    for fullscreen in [false, true] {
        let (mut app, _home) = status_app("local", "fixture-model", Some("high"));
        app.fullscreen = fullscreen;
        app.set_draft("draft before drop");
        app.apply(Update::Snapshot(Box::new(ViewSnapshot {
            session_id: "s1".into(),
            approvals: vec![crate::model::view::ApprovalView {
                member: None,
                request_id: "r1".into(),
                branch_id: "main".into(),
                reason: "shell command".into(),
                tool_name: "exec".into(),
                tool_input: serde_json::Value::Null,
                env: None,
                grant: None,
                always: None,
            }],
            ..ViewSnapshot::default()
        })));
        assert!(matches!(app.prompt, Some(Prompt::Permission(_))));

        app.apply(Update::Reconnecting);
        assert_eq!(app.composer.text(), "draft before drop");
        let reconnecting_frame: Vec<String> = app
            .frame((100, 24))
            .live
            .iter()
            .map(|row| strip_escapes(row))
            .collect();
        assert!(
            reconnecting_frame
                .iter()
                .any(|row| row.contains("Reconnecting to App Server…")),
            "fullscreen: {fullscreen}\n{}",
            reconnecting_frame.join("\n")
        );
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.composer.text(), "draft before drop");
        let draft_kept_frame: Vec<String> = app
            .frame((100, 24))
            .live
            .iter()
            .map(|row| strip_escapes(row))
            .collect();
        assert!(
            draft_kept_frame
                .iter()
                .any(|row| row.contains("Reconnecting to App Server… draft kept")),
            "fullscreen: {fullscreen}\n{}",
            draft_kept_frame.join("\n")
        );

        app.apply(Update::Reconnected {
            same_instance: true,
            interrupted: false,
        });
        assert!(matches!(app.prompt, Some(Prompt::Permission(_))));
        assert_eq!(app.composer.text(), "draft before drop");

        app.apply(Update::Reconnecting);
        app.apply(Update::Snapshot(Box::new(ViewSnapshot {
            session_id: "s1".into(),
            ..ViewSnapshot::default()
        })));
        app.apply(Update::Reconnected {
            same_instance: false,
            interrupted: true,
        });
        assert!(app.prompt.is_none());
        assert_eq!(app.composer.text(), "draft before drop");
        let interrupted_frame: Vec<String> = app
            .frame((100, 24))
            .live
            .iter()
            .map(|row| strip_escapes(row))
            .collect();
        assert!(
            interrupted_frame.iter().any(|row| {
                row.contains(
                    "Reconnected to App Server; previous turn interrupted. Continue below.",
                )
            }),
            "fullscreen: {fullscreen}\n{}",
            interrupted_frame.join("\n")
        );

        app.apply(Update::Reconnecting);
        let outcome = app.handle(InputEvent::Key(crate::ui::terminal::KeyEvent::new(
            KeyCode::Char('c'),
            Modifiers::CTRL,
        )));
        assert!(matches!(outcome, Outcome::Exit(130)));
    }
}

#[test]
pub(super) fn a_slot_wider_than_the_border_is_not_replaced_by_the_phase() {
    for fullscreen in [false, true] {
        let (mut app, _home) = status_app("local", "fixture-model", Some("high"));
        app.fullscreen = fullscreen;
        app.apply(Update::Snapshot(Box::new(ViewSnapshot {
            session_id: "s1".into(),
            running: true,
            retry: Some(crate::model::view::RetryView {
                attempt: 2,
                max_attempts: 8,
                retry_at_ms: retry_at(60_000),
                kind: dim_agent_types::ModelFailureKind::ServerError,
                reason: Some("The provider reported a server error".into()),
            }),
            ..ViewSnapshot::default()
        })));
        app.set_notice("Interrupt requested; Ctrl+C again to exit");
        let (_, bottom, _) = composer_chrome(&mut app, 40);
        assert!(
            bottom.starts_with(" ╰─ Interrupt requested; Ctrl+C aga"),
            "fullscreen {fullscreen}: the notice leads the corner: {bottom}"
        );
        assert!(
            !bottom.contains("Retrying"),
            "fullscreen {fullscreen}: {bottom}"
        );
        assert!(
            !bottom.contains("server error"),
            "fullscreen {fullscreen}: {bottom}"
        );
        assert!(
            !bottom.contains("esc interrupt"),
            "fullscreen {fullscreen}: {bottom}"
        );
        app.notice = None;
    }
}

#[test]
pub(super) fn a_bottom_corner_without_run_or_slot_drops_its_lowest_parts_first() {
    for fullscreen in [false, true] {
        let (mut app, _home) = status_app("local", "fixture-model", Some("high"));
        app.fullscreen = fullscreen;
        app.context = Some(crate::model::session::ContextReading {
            input: 98_300,
            window: 256_000,
            threshold: 900_000,
        });
        app.apply(Update::Snapshot(Box::new(ViewSnapshot {
            session_id: "s1".into(),
            tasks: vec![background_task("t1", "cargo build")],
            goal: Some(dim_agent_types::GoalView {
                objective: "ship".into(),
                status: dim_agent_types::GoalViewStatus::Active,
                evaluator: false,
            }),
            ..ViewSnapshot::default()
        })));

        let (_, bottom, _) = composer_chrome(&mut app, 60);
        assert!(bottom.contains("◎ goal active"), "{bottom}");
        assert!(bottom.contains("98.3K"), "{bottom}");

        let (_, bottom, _) = composer_chrome(&mut app, 32);
        assert!(bottom.contains("◎ goal active"), "{bottom}");
        assert!(!bottom.contains("98.3K"), "{bottom}");

        app.set_notice("Interrupt requested; Ctrl+C again to exit");
        let (_, bottom, _) = composer_chrome(&mut app, 40);
        assert!(
            bottom.starts_with(" ╰─ Interrupt requested; Ctrl+C aga"),
            "the slot is clipped from its end at the left edge: {bottom}"
        );
        assert!(!bottom.contains("exit"), "{bottom}");
        assert!(!bottom.contains("background"), "{bottom}");
        assert!(!bottom.contains("goal"), "{bottom}");
        assert!(!bottom.contains("dima-probe"), "{bottom}");
        app.notice = None;

        app.apply(Update::Snapshot(Box::new(ViewSnapshot {
            session_id: "s1".into(),
            running: true,
            retry: Some(crate::model::view::RetryView {
                attempt: 2,
                max_attempts: 8,
                retry_at_ms: retry_at(60_000),
                kind: dim_agent_types::ModelFailureKind::ServerError,
                reason: Some("The provider reported a server error".into()),
            }),
            tasks: vec![background_task("t1", "cargo build")],
            goal: Some(dim_agent_types::GoalView {
                objective: "ship".into(),
                status: dim_agent_types::GoalViewStatus::Active,
                evaluator: false,
            }),
            ..ViewSnapshot::default()
        })));
        app.set_notice("Interrupt requested; Ctrl+C again to exit");
        let (_, bottom, _) = composer_chrome(&mut app, 40);
        assert!(
            bottom.starts_with(" ╰─ Interrupt requested; Ctrl+C aga"),
            "fullscreen {fullscreen}: the notice leads the running corner: {bottom}"
        );
        assert!(
            !bottom.contains("Retrying"),
            "fullscreen {fullscreen}: {bottom}"
        );
        app.notice = None;

        app.apply(Update::Snapshot(Box::new(ViewSnapshot {
            session_id: "s1".into(),
            running: true,
            retry: Some(crate::model::view::RetryView {
                attempt: 2,
                max_attempts: 8,
                retry_at_ms: retry_at(60_000),
                kind: dim_agent_types::ModelFailureKind::ServerError,
                reason: Some("The provider reported a server error".into()),
            }),
            goal: Some(dim_agent_types::GoalView {
                objective: "ship".into(),
                status: dim_agent_types::GoalViewStatus::Active,
                evaluator: false,
            }),
            ..ViewSnapshot::default()
        })));
        let (_, bottom, _) = composer_chrome(&mut app, 40);
        assert!(
            bottom.contains("Retrying 2/8 in"),
            "fullscreen {fullscreen}: {bottom}"
        );
        assert!(
            !bottom.contains("◎ goal active"),
            "fullscreen {fullscreen}: {bottom}"
        );
        assert!(
            !bottom.contains("esc interrupt"),
            "fullscreen {fullscreen}: {bottom}"
        );
    }
}

#[test]
pub(super) fn a_retry_keeps_the_stop_shortcut_on_the_border_before_its_reason() {
    for fullscreen in [false, true] {
        let (mut app, _home) = status_app("local", "fixture-model", Some("high"));
        app.fullscreen = fullscreen;
        app.apply(Update::Snapshot(Box::new(ViewSnapshot {
            session_id: "s1".into(),
            running: true,
            retry: Some(crate::model::view::RetryView {
                attempt: 2,
                max_attempts: 8,
                retry_at_ms: retry_at(60_000),
                kind: dim_agent_types::ModelFailureKind::ServerError,
                reason: Some(
                    "The provider reported a server error: The server is overloaded and cannot take more requests right now"
                        .into(),
                ),
            }),
            ..ViewSnapshot::default()
        })));
        for cols in [100u16, 60, 48, 40] {
            let (_, bottom, footer) = composer_chrome(&mut app, cols);
            assert!(
                bottom.contains("Retrying 2/8 in"),
                "{cols} columns, fullscreen {fullscreen}: the retry phase is on the border: {bottom}"
            );
            assert!(!footer.contains("esc interrupt"), "{cols}: {footer}");
            assert!(
                !bottom.contains("server error"),
                "{cols} columns: the long reason is dropped before the slot: {bottom}"
            );
            if cols >= 48 {
                assert!(
                    bottom.contains("Retrying 2/8 in"),
                    "{cols} columns keeps the phase beside the slot: {bottom}"
                );
            }
        }
    }
}

#[test]
pub(super) fn both_modes_unify_composer_borders_and_keep_permission_only_on_the_footer() {
    let (mut app, _home) = status_app("local", "fixture-model", Some("high"));
    app.context = Some(crate::model::session::ContextReading {
        input: 98_300,
        window: 1_000_000,
        threshold: 900_000,
    });

    for fullscreen in [false, true] {
        app.fullscreen = fullscreen;
        let (top, bottom, footer) = composer_chrome(&mut app, 100);
        assert!(top.contains("local / fixture-model · high"), "{top}");
        assert!(
            !top.contains("thinking…") && !top.contains("working…"),
            "{top}"
        );
        assert!(
            !bottom.contains("thinking…") && !bottom.contains("working…"),
            "{bottom}"
        );
        assert!(!bottom.contains("esc interrupt"), "{bottom}");
        assert!(bottom.contains("98.3K / 1M"), "{bottom}");
        assert!(bottom.contains("/private/tmp/dima-probe"), "{bottom}");
        assert!(footer.contains("⏵⏵ Workspace write"), "{footer}");
        assert!(!footer.contains("local / fixture-model"), "{footer}");
        assert!(!footer.contains("98.3K / 1M"), "{footer}");
    }

    let mut thinking_row = (*message(false)).clone();
    thinking_row.row_id = "t1".into();
    thinking_row.kind = RowKind::Thinking;
    thinking_row.text = "thinking about it".into();
    thinking_row.streaming = true;
    app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        running: true,
        rows: vec![std::sync::Arc::new(thinking_row)],
        ..ViewSnapshot::default()
    })));
    for fullscreen in [false, true] {
        app.fullscreen = fullscreen;
        let (top, bottom, footer) = composer_chrome(&mut app, 100);
        assert!(top.contains("local / fixture-model · high"), "{top}");
        assert!(!top.contains("thinking…"), "{top}");
        assert!(bottom.contains("thinking…"), "{bottom}");
        assert!(bottom.contains("98.3K / 1M"), "{bottom}");
        assert!(bottom.contains("/private/tmp/dima-probe"), "{bottom}");
        assert!(footer.contains("⏵⏵ Workspace write"), "{footer}");
        assert!(!footer.contains("(shift+tab to cycle)"), "{footer}");
        assert!(!footer.contains("esc interrupt"), "{footer}");
        assert!(!footer.contains("98.3K / 1M"), "{footer}");
        assert!(!footer.contains("local / fixture-model"), "{footer}");

        app.run_started = Some(Instant::now() - Duration::from_secs(1));
        let (top, bottom, footer) = composer_chrome(&mut app, 60);
        assert!(top.contains("local / fixture-model · high"), "{top}");
        assert!(!top.contains("thinking…"), "{top}");
        assert!(bottom.contains("thinking…"), "{bottom}");
        assert!(!bottom.contains("esc interrupt"), "{bottom}");
        assert!(bottom.contains("98.3K / 1M"), "{bottom}");
        assert!(
            bottom.contains("…ivate/tmp/dima-probe ─╯")
                && !bottom.contains("/private/tmp/dima-probe"),
            "place shortens from the left to its tail, without the full workspace path: {bottom}"
        );
        assert!(!footer.contains("esc interrupt"), "{footer}");
        assert!(!footer.contains("local / fixture-model"), "{footer}");

        app.run_started = Some(Instant::now() - Duration::from_secs(1));
        let (top, bottom, _) = composer_chrome(&mut app, 24);
        assert!(!top.contains("local / fixture-model"), "{top}");
        assert!(bottom.contains("thinking…"), "{bottom}");
        assert!(!bottom.contains("esc interrupt"), "{bottom}");
    }
}

#[test]
fn scrollback_composer_handles_notices_approvals_questions_retry_disconnect_shell_and_unread() {
    use crate::model::view::{ApprovalView, RetryView};
    use dim_agent_types::ModelFailureKind;

    let (mut app, _home) = status_app("local", "fixture-model", None);

    app.set_notice("Press Ctrl+C again to exit");
    let (top, bottom, footer) = composer_chrome(&mut app, 100);
    assert!(top.contains("local / fixture-model"), "{top}");
    assert!(bottom.contains("Press Ctrl+C again to exit"), "{bottom}");
    assert!(footer.contains("⏵⏵ Workspace write"), "{footer}");
    assert!(!footer.contains("Press Ctrl+C again to exit"), "{footer}");
    assert!(!footer.contains("local / fixture-model"), "{footer}");
    app.notice = None;

    app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        approvals: vec![ApprovalView {
            member: None,
            branch_id: "main".into(),
            request_id: "req-1".into(),
            tool_name: "exec".into(),
            reason: "run".into(),
            tool_input: serde_json::json!({"command": "echo hi"}),
            env: None,
            grant: None,
            always: None,
        }],
        ..ViewSnapshot::default()
    })));
    app.prompt = None;
    let (_, bottom, footer) = composer_chrome(&mut app, 100);
    assert!(bottom.contains("permission required"), "{bottom}");
    assert!(!footer.contains("permission required"), "{footer}");

    app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        questions: vec![questions()],
        ..ViewSnapshot::default()
    })));
    app.prompt = None;
    let (_, bottom, footer) = composer_chrome(&mut app, 100);
    assert!(bottom.contains("answer required"), "{bottom}");
    assert!(!footer.contains("answer required"), "{footer}");

    app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        running: true,
        retry: Some(RetryView {
            attempt: 2,
            max_attempts: 8,
            retry_at_ms: retry_at(30_000),
            kind: ModelFailureKind::ServerError,
            reason: Some("The server is overloaded".into()),
        }),
        ..ViewSnapshot::default()
    })));
    for cols in [100, 60] {
        let (top, bottom, footer) = composer_chrome(&mut app, cols);
        assert!(!top.contains("Retrying"), "{cols}: {top}");
        assert!(bottom.contains("Retrying 2/8 in"), "{cols}: {bottom}");
        assert!(!bottom.contains("esc interrupt"), "{cols}: {bottom}");
        assert!(!footer.contains("Retrying"), "{cols}: {footer}");
    }

    app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        ..ViewSnapshot::default()
    })));
    app.failure = Some("daemon disconnected".into());
    let (_, bottom, footer) = composer_chrome(&mut app, 100);
    assert!(bottom.contains("Disconnected · draft kept"), "{bottom}");
    assert!(!footer.contains("Disconnected · draft kept"), "{footer}");
    app.failure = None;

    app.handle_input(InputEvent::Key(crate::ui::terminal::KeyEvent::new(
        KeyCode::Char('!'),
        Modifiers::NONE,
    )));
    let (top, bottom, _) = composer_chrome(&mut app, 100);
    assert!(top.contains("! shell mode"), "{top}");
    assert!(top.contains("local / fixture-model"), "{top}");
    assert!(!bottom.contains("! shell mode"), "{bottom}");
    app.handle_input(InputEvent::Key(crate::ui::terminal::KeyEvent::new(
        KeyCode::Backspace,
        Modifiers::NONE,
    )));

    let mut unread = ViewSnapshot {
        session_id: "s1".into(),
        running: true,
        ..ViewSnapshot::default()
    };
    unread.unread_lines.insert("b-7c".into());
    app.apply(Update::Snapshot(Box::new(unread)));
    let (_, wide_bottom, _) = composer_chrome(&mut app, 100);
    assert!(wide_bottom.contains("working…"), "{wide_bottom}");
    assert!(!wide_bottom.contains("esc interrupt"), "{wide_bottom}");
    assert!(wide_bottom.contains("Unread (1) · /lines"), "{wide_bottom}");
    let (_, narrow_bottom, _) = composer_chrome(&mut app, 60);
    assert!(narrow_bottom.contains("working…"), "{narrow_bottom}");
    assert!(!narrow_bottom.contains("esc interrupt"), "{narrow_bottom}");
    assert!(
        narrow_bottom.contains("Unread (1) · /lines"),
        "{narrow_bottom}"
    );

    app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        approvals: vec![ApprovalView {
            member: None,
            branch_id: "main".into(),
            request_id: "req-2".into(),
            tool_name: "exec".into(),
            reason: "run".into(),
            tool_input: serde_json::json!({"command": "echo hi"}),
            env: None,
            grant: None,
            always: None,
        }],
        ..ViewSnapshot::default()
    })));
    assert!(matches!(app.prompt, Some(Prompt::Permission(_))));
    app.apply(Update::Failed("daemon disconnected".into()));
    let live: Vec<String> = app
        .frame((100, 24))
        .live
        .iter()
        .map(|row| crate::ui::render::panel::strip_escapes(row))
        .collect();
    assert_eq!(
        live.iter()
            .filter(|row| row.contains("Disconnected · draft kept"))
            .count(),
        1,
        "{live:?}"
    );
}

impl SessionPort for Recorder {
    fn send(&self, command: Command) {
        self.0.borrow_mut().push(command);
    }
    fn drain(&self) -> Vec<Update> {
        Vec::new()
    }
    fn shutdown(self: Box<Self>) {}
}

#[test]
pub(super) fn fullscreen_theme_picker_restores_visible_cursor() {
    use crate::ui::render::testterm::Emu;
    use crate::ui::terminal::{MouseEvent, MouseKind};
    use crate::ui::theme::{Appearance, ColorMode};

    let size = (80, 24);
    for key in [KeyCode::Enter, KeyCode::Esc] {
        let mut drawn = Drawn::new(size, None, true);
        let app = &mut drawn.app;
        let emu = &mut drawn.emu;
        app.set_fullscreen(true);
        app.theme_context = Some(ThemeContext {
            mode: ColorMode::TrueColor,
            appearance: Appearance::Dark,
            background: None,
            active: "system".into(),
        });
        let mut screen = FullScreen::new(size, true);
        let paint = |app: &mut App, screen: &mut FullScreen, emu: &mut Emu| {
            if app.take_reflow_request() {
                screen.relayout(size.0);
            }
            let bytes = screen.render(&app.frame(size), size, &app.palette, app);
            emu.feed(&bytes);
            bytes
        };
        paint(app, &mut screen, emu);
        typed(app, "/theme");
        press(app, KeyCode::Enter);
        let picker = paint(app, &mut screen, emu);
        assert!(picker.windows(6).any(|bytes| bytes == b"\x1b[?25l"));
        press(app, KeyCode::Down);
        paint(app, &mut screen, emu);
        assert!(!emu.cursor_visible);
        press(app, key);
        let closed = paint(app, &mut screen, emu);
        assert!(
            closed.windows(6).any(|bytes| bytes == b"\x1b[?25h") && emu.cursor_visible,
            "closing the theme picker with {key:?} must show the terminal cursor"
        );
        if key == KeyCode::Esc {
            press(app, KeyCode::Esc);
            press(app, KeyCode::Esc);
        }
        typed(app, "abcdef");
        paint(app, &mut screen, emu);
        let row = emu.cy;
        let line = emu.row(row);
        let start = line.find("abcdef").unwrap();
        let column = line[..start].chars().count() + 2;
        let event = |kind| MouseEvent {
            kind,
            column: column as u16,
            row: row as u16,
        };
        screen.mouse(event(MouseKind::Press), app);
        let MouseOutcome::Composer { cell, area } = screen.mouse(event(MouseKind::Release), app)
        else {
            panic!("the draft cell must accept composer clicks");
        };
        screen.clear_focus();
        app.composer.click(cell, area);
        paint(app, &mut screen, emu);
        assert_eq!((emu.cursor_visible, emu.cx, emu.cy), (true, column, row));
        typed(app, "X");
        paint(app, &mut screen, emu);
        assert!(emu.row(row).contains("abXcdef"));
    }
}

#[test]
pub(super) fn model_labels_share_highlighting_and_fullscreen_clicks_open_the_picker() {
    use crate::ui::render::panel::strip_escapes;
    use crate::ui::terminal::{MouseEvent, MouseKind};

    for fullscreen in [false, true] {
        for cols in [100, 26, 18] {
            let size = (cols, 24);
            let mut drawn = Drawn::new(size, None, true);
            let app = &mut drawn.app;
            app.fullscreen = fullscreen;
            app.apply(Update::Ready(Configuration {
                catalog_provider_id: None,
                provider_id: "test".into(),
                model_id: "model".into(),
                model_preferences: Some(dim_agent_types::ModelPreferences {
                    reasoning_effort: Some("high".into()),
                    ..Default::default()
                }),
                capability_snapshot: None,
                auto_compact_window: None,
                auto_compact_window_explicit: false,
            }));
            app.composer.set_draft("keep draft");
            let frame = app.frame(size);
            let label = frame.live.iter().find_map(|row| {
                let text = strip_escapes(row);
                text.find("test / model").map(|start| {
                    let label = if text[start..].contains("· high") {
                        "test / model · high"
                    } else {
                        "test / model"
                    };
                    assert!(row.contains(&fg(label, &app.palette.highlight)), "{row:?}");
                    label
                })
            });
            assert_eq!(
                label,
                match cols {
                    100 => Some("test / model · high"),
                    26 => Some("test / model"),
                    _ => None,
                }
            );
            if !fullscreen || label.is_none() {
                assert!(frame.model_label.is_none());
                continue;
            }
            let mut screen = FullScreen::new(size, true);
            let mut emu = crate::ui::render::testterm::Emu::new(cols as usize, 24);
            emu.feed(&screen.render(&frame, size, &app.palette, app));
            let rows = emu.rows_text();
            let row = rows
                .iter()
                .position(|row| row.contains(label.unwrap()))
                .unwrap();
            let column = rows[row].chars().position(|ch| ch == 't').unwrap();
            let event = |kind, column| MouseEvent {
                kind,
                column: column as u16,
                row: row as u16,
            };
            for column in [column - 1, column + label.unwrap().chars().count()] {
                screen.mouse(event(MouseKind::Press, column), app);
                assert_ne!(
                    screen.mouse(event(MouseKind::Release, column), app),
                    MouseOutcome::Models
                );
            }
            screen.mouse(event(MouseKind::Press, column), app);
            screen.mouse(event(MouseKind::Drag, column), app);
            assert_ne!(
                screen.mouse(event(MouseKind::Release, column), app),
                MouseOutcome::Models
            );
            screen.mouse(event(MouseKind::Press, column), app);
            let resized = (cols - 1, 24);
            screen.resize(resized);
            assert_ne!(
                screen.mouse(event(MouseKind::Release, column), app),
                MouseOutcome::Models
            );
            screen.mouse(event(MouseKind::Press, column), app);
            assert_ne!(
                screen.mouse(event(MouseKind::Release, column), app),
                MouseOutcome::Models
            );
            screen.render(&app.frame(size), size, &app.palette, app);
            for column in [column, column + label.unwrap().chars().count() - 1] {
                screen.mouse(event(MouseKind::Press, column), app);
                screen.render(&app.frame(size), size, &app.palette, app);
                assert_eq!(
                    screen.mouse(event(MouseKind::Release, column), app),
                    MouseOutcome::Models
                );
            }
            app.run_command("models", "");
            let frame = app.frame(size);
            emu.feed(&screen.render(&frame, size, &app.palette, app));
            assert!(emu.rows_text().join("\n").contains("Conversation model"));
            assert_ne!(
                screen.mouse(event(MouseKind::Press, column), app),
                MouseOutcome::Models
            );
            assert_ne!(
                screen.mouse(event(MouseKind::Release, column), app),
                MouseOutcome::Models
            );
            press(app, KeyCode::Esc);
            assert_eq!(app.composer.text(), "keep draft");
        }
    }
}

#[test]
pub(super) fn settings_omits_model_selection_and_model_command_keeps_it() {
    for fullscreen in [false, true] {
        let mut drawn = Drawn::new((100, 32), None, true);
        drawn.app.fullscreen = fullscreen;
        let screen = |drawn: &mut Drawn| {
            if fullscreen {
                let frame = drawn.app.frame(drawn.size);
                let mut screen = FullScreen::new(drawn.size, true);
                let bytes = screen.render(&frame, drawn.size, &drawn.app.palette, &drawn.app);
                let mut terminal = crate::ui::render::testterm::Emu::new(100, 32);
                terminal.feed(&bytes);
                terminal.rows_text().join("\n")
            } else {
                drawn.emu.rows_text().join("\n")
            }
        };
        typed(&mut drawn.app, "/settings");
        drawn.key(KeyCode::Enter);
        let settings = screen(&mut drawn);
        assert!(settings.contains("Settings"), "{settings}");
        assert!(settings.contains("Default send mode"), "{settings}");
        assert!(!settings.contains("File access"), "{settings}");
        assert!(!settings.contains("Tool approval"), "{settings}");
        assert!(!settings.contains("Execution"), "{settings}");
        assert!(!settings.contains("Model"), "{settings}");
        drawn.key(KeyCode::End);
        let settings = screen(&mut drawn);
        assert!(settings.contains("Command sandbox"), "{settings}");
        assert!(settings.contains("Permission"), "{settings}");
        drawn.key(KeyCode::Esc);
        drawn.key(KeyCode::Esc);
        drawn.key(KeyCode::Esc);
        typed(&mut drawn.app, "/model");
        drawn.key(KeyCode::Enter);
        let models = screen(&mut drawn);
        assert!(models.contains("Conversation model"), "{models}");
    }
}

#[test]
pub(super) fn account_usage_stays_safe_and_fits_after_reflow_and_in_login() {
    use crate::model::session::Usage;
    use crate::ui::render::panel::{strip_escapes, visible_width};
    use crate::ui::theme::{Appearance, ColorMode};

    let usage: Usage = serde_json::from_value(serde_json::json!({
        "plan":{"name":"\u{1b}]2;injected-title\u{7}Pro","status":"active"},
        "credits":{"usedUnits":25000,"totalUnits":300000},
        "features":[{"key":"web_\u{1b}[2Jsearch","unlimited":true}]
    }))
    .unwrap();
    for theme in [
        test_theme(),
        Theme::system(ColorMode::TrueColor, Appearance::Light, None),
        Theme::named("monokai-dark", ColorMode::TrueColor, Appearance::Dark, None),
    ] {
        let home = tempfile::tempdir().unwrap();
        let mut app = App::new(
            Box::new(Idle),
            MarkdownRenderer::new(&theme),
            theme.palette.clone(),
            home.path().to_path_buf(),
            "/work".into(),
        );
        app.frame((80, 32));
        app.apply(Update::UsageReport(Ok(usage.clone())));
        let committed = app.frame((80, 32)).commits.join("\n");
        assert!(strip_escapes(&committed).contains("Pro · active"));
        assert!(!committed.contains("injected-title"));
        assert!(!committed.contains("\u{1b}[2J"));
        let index = app.len() - 1;
        for (cols, filled, empty) in [(80, 3, 37), (40, 3, 33), (16, 1, 11)] {
            let rows = app.rows(index, cols);
            let plain: Vec<_> = rows.iter().map(|row| strip_escapes(row)).collect();
            assert!(
                rows.iter().all(|row| visible_width(row) <= cols),
                "{rows:?}"
            );
            let bar = format!("{}{}", "█".repeat(filled), "░".repeat(empty));
            assert!(plain.iter().any(|row| row.trim() == bar), "{plain:?}");
            if cols >= 40 {
                assert!(
                    plain.iter().any(|row| row.contains("Web search")),
                    "{plain:?}"
                );
            }
        }

        let mut panel_usage = usage.clone();
        let plan = panel_usage.plan.as_mut().unwrap();
        plan.name = Some("A very long plan 名称".repeat(10));
        plan.status = Some("\u{1b}[2Jactive\nstatus".into());
        plan.price_amount = Some(100.0);
        plan.price_currency = Some("\u{1b}]2;injected-title\u{7}custom".into());
        plan.price_interval = Some("\u{1b}[2Jperiod".into());
        let mut view = OauthView::dim(DIM_OAUTH_ID, "DimAgent", 0);
        view.set_account(Ok(Some(crate::model::session::Account {
            issuer: "fixture".into(),
            subject: "signed-in".into(),
            name: None,
            email: None,
        })));
        view.set_usage(Ok(panel_usage));
        for width in [80, 40] {
            let rows = view.render(width, 32, &theme.palette);
            assert!(
                rows.iter().all(|row| visible_width(row) <= width),
                "{rows:?}"
            );
            assert!(rows.iter().all(|row| !row.contains(['\n', '\t'])));
            assert!(
                rows.iter()
                    .all(|row| !row.contains("injected-title") && !row.contains("\u{1b}[2J"))
            );
            assert!(rows.iter().any(|row| strip_escapes(row).contains("…")));
        }
    }
}

#[test]
pub(super) fn the_offer_truncates_to_the_composer_and_hides_below_twenty_columns() {
    let home = tempfile::tempdir().unwrap();
    let theme = test_theme();
    let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let mut app = App::new(
        Box::new(Recorder(sent)),
        MarkdownRenderer::new(&theme),
        theme.palette.clone(),
        home.path().to_path_buf(),
        "/work".into(),
    );
    app.apply(Update::SuggestionOffer {
        turn_id: "turn".into(),
        text: "run the tests and commit the change".into(),
    });
    let live = |app: &mut App, cols: u16, rows: u16| {
        crate::ui::render::panel::strip_escapes(&app.frame((cols, rows)).live.join("\n"))
    };
    assert!(live(&mut app, 80, 24).contains("run the tests and commit the change"));
    assert!(live(&mut app, 30, 24).contains("run the tests and co…"));
    let narrow = live(&mut app, 19, 24);
    assert!(!narrow.contains("run the tests"), "{narrow}");
    assert!(narrow.contains("Ask anythi"), "{narrow}");
}

#[test]
pub(super) fn the_prompt_suggestion_row_shows_the_daemons_value_and_writes_the_flip() {
    let home = tempfile::tempdir().unwrap();
    let theme = test_theme();
    let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let mut app = App::new(
        Box::new(Recorder(sent.clone())),
        MarkdownRenderer::new(&theme),
        theme.palette.clone(),
        home.path().to_path_buf(),
        "/work".into(),
    );
    let key = |code| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, Modifiers::NONE));
    app.apply(Update::SuggestionMethods(true));
    app.run_command("settings", "");
    assert!(matches!(
        sent.borrow().first(),
        Some(Command::ReadSuggestionSetting)
    ));
    app.apply(Update::SuggestionSetting(Ok(SuggestionSetting {
        revision: "r1".into(),
        document: dim_agent_capabilities::agent_loop::prompt_suggestion::PromptSuggestionConfig {
            enabled: false,
            max_chars: 80,
            max_unused: 20,
        },
    })));
    let row = |app: &mut App| {
        let live = crate::ui::render::panel::strip_escapes(&app.frame((100, 40)).live.join("\n"));
        let line = live
            .lines()
            .find(|line| line.contains("Prompt suggestion"))
            .expect("the switch's row")
            .to_owned();
        line.split("Prompt suggestion")
            .nth(1)
            .expect("the row's value")
            .trim_start()
            .to_owned()
    };
    assert!(row(&mut app).starts_with("off"));
    for _ in 0..9 {
        app.handle_input(key(KeyCode::Down));
    }
    app.handle_input(key(KeyCode::Enter));
    assert!(matches!(
        sent.borrow().last(),
        Some(Command::SaveSuggestionSetting {
            expected_revision,
            enabled: true,
            max_chars: 80,
            max_unused: 20,
        }) if expected_revision == "r1"
    ));
    app.apply(Update::SuggestionSetting(Ok(SuggestionSetting {
        revision: "r2".into(),
        document: dim_agent_capabilities::agent_loop::prompt_suggestion::PromptSuggestionConfig {
            enabled: true,
            max_chars: 80,
            max_unused: 20,
        },
    })));
    assert!(row(&mut app).starts_with("on"));
}

mod compaction_row {
    use super::*;
    use crate::model::session::CompactionSetting;
    use dim_agent_types::compaction_settings::{CompactionSettings, CompactionWindowSpec};

    pub(super) fn fixture() -> (
        App,
        tempfile::TempDir,
        std::rc::Rc<std::cell::RefCell<Vec<Command>>>,
    ) {
        let home = tempfile::tempdir().unwrap();
        let theme = test_theme();
        let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut app = App::new(
            Box::new(Recorder(sent.clone())),
            MarkdownRenderer::new(&theme),
            theme.palette.clone(),
            home.path().to_path_buf(),
            "/work".into(),
        );
        app.apply(Update::Ready(Configuration {
            catalog_provider_id: None,
            provider_id: "prov".into(),
            model_id: "mod".into(),
            model_preferences: None,
            auto_compact_window: None,
            auto_compact_window_explicit: false,
            capability_snapshot: None,
        }));
        app.open_settings(Setting::Compaction);
        (app, home, sent)
    }

    pub(super) fn key(code: KeyCode) -> InputEvent {
        InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, Modifiers::NONE))
    }

    pub(super) fn document(entries: &[(&str, CompactionWindowSpec)]) -> CompactionSettings {
        CompactionSettings {
            default: CompactionWindowSpec::Auto,
            models: entries
                .iter()
                .map(|(key, spec)| (key.to_string(), *spec))
                .collect(),
        }
    }

    pub(super) fn read_update(entries: &[(&str, CompactionWindowSpec)]) -> Update {
        Update::CompactionRead(Ok(CompactionSetting {
            revision: "r1".into(),
            document: document(entries),
            capacity: None,
        }))
    }

    pub(super) fn panel_text(app: &mut App) -> String {
        let frame = app.frame((100, 40));
        let rows = frame
            .overlay
            .as_ref()
            .map_or(&frame.live, |overlay| &overlay.rows);
        crate::ui::render::panel::strip_escapes(&rows.join("\n"))
    }

    pub(super) fn row(app: &mut App) -> String {
        let frame = app.frame((100, 40));
        let rows = frame
            .overlay
            .as_ref()
            .map_or(&frame.live, |overlay| &overlay.rows);
        let live = crate::ui::render::panel::strip_escapes(&rows.join("\n"));
        let line = live
            .lines()
            .find(|line| line.contains("Compaction window "))
            .expect("the compaction row");
        line.split("Compaction window")
            .nth(1)
            .expect("the row's value")
            .trim_start()
            .to_owned()
    }

    #[test]
    pub(super) fn the_row_shows_the_exact_key_and_the_fallback() {
        let (mut app, _home, _sent) = fixture();
        app.apply(read_update(&[]));
        assert!(
            row(&mut app).starts_with("auto"),
            "no exact key: auto, {}",
            row(&mut app)
        );
        app.apply(read_update(&[(
            "prov/mod",
            CompactionWindowSpec::Percent(15.0),
        )]));
        assert!(
            row(&mut app).starts_with("15%"),
            "the exact key's literal, {}",
            row(&mut app)
        );
    }

    #[test]
    pub(super) fn the_row_shows_the_bare_key_and_the_default_in_force() {
        let (mut app, _home, _sent) = fixture();
        app.apply(read_update(&[("mod", CompactionWindowSpec::Percent(15.0))]));
        assert!(
            row(&mut app).starts_with("15%"),
            "the bare model key is the window in force: {}",
            row(&mut app)
        );
        app.apply(Update::CompactionRead(Ok(CompactionSetting {
            revision: "r1".into(),
            document: CompactionSettings {
                default: CompactionWindowSpec::Tokens(400_000),
                models: std::collections::BTreeMap::new(),
            },
            capacity: None,
        })));
        assert!(
            row(&mut app).starts_with("400000"),
            "the default is the window in force: {}",
            row(&mut app)
        );
    }

    #[test]
    pub(super) fn enter_edits_the_exact_key_inline() {
        let (mut app, _home, sent) = fixture();
        app.apply(read_update(&[]));
        app.handle_input(key(KeyCode::Enter));
        for c in "50%".chars() {
            app.handle_input(key(KeyCode::Char(c)));
        }
        app.handle_input(key(KeyCode::Enter));
        assert!(
            matches!(
                sent.borrow().last(),
                Some(Command::SaveCompactionSetting {
                    expected_revision,
                    provider_id,
                    model_id,
                    entry: Some(CompactionWindowSpec::Percent(percent)),
                    document,
                    ..
                }) if expected_revision == "r1"
                    && provider_id == "prov"
                    && model_id == "mod"
                    && *percent == 50.0
                    && document.models.get("prov/mod")
                        == Some(&CompactionWindowSpec::Percent(50.0))
            ),
            "the exact-key write was not sent"
        );
    }

    #[test]
    pub(super) fn an_empty_submission_and_r_remove_an_existing_exact_key_only() {
        let (mut app, _home, sent) = fixture();
        app.apply(read_update(&[(
            "prov/mod",
            CompactionWindowSpec::Percent(15.0),
        )]));
        app.handle_input(key(KeyCode::Char('r')));
        assert!(
            matches!(
                sent.borrow().last(),
                Some(Command::SaveCompactionSetting {
                    entry: None,
                    document,
                    ..
                }) if !document.models.contains_key("prov/mod")
            ),
            "the removal write was not sent"
        );
        sent.borrow_mut().clear();
        app.apply(Update::CompactionWrite {
            result: Ok(CompactionSetting {
                revision: "r2".into(),
                document: document(&[]),
                capacity: None,
            }),
            raised: None,
        });
        assert!(
            row(&mut app).starts_with("auto"),
            "the removal repaints the row to the fallback: {}",
            row(&mut app)
        );
        app.handle_input(key(KeyCode::Char('r')));
        assert!(
            !matches!(
                sent.borrow().last(),
                Some(Command::SaveCompactionSetting { .. })
            ),
            "r without a key writes nothing"
        );
        app.handle_input(key(KeyCode::Enter));
        app.handle_input(key(KeyCode::Enter));
        assert!(
            !matches!(
                sent.borrow().last(),
                Some(Command::SaveCompactionSetting { .. })
            ),
            "an empty submission without a key writes nothing"
        );
    }

    #[test]
    pub(super) fn the_row_is_unavailable_without_a_model_or_a_read() {
        let (mut app, _home, sent) = fixture();
        app.apply(Update::NoModel);
        app.apply(read_update(&[]));
        assert!(
            row(&mut app).starts_with("Not available"),
            "no model: {}",
            row(&mut app)
        );
        app.handle_input(key(KeyCode::Enter));
        assert!(
            !matches!(
                sent.borrow().last(),
                Some(Command::SaveCompactionSetting { .. })
            ),
            "editing is refused"
        );
        let (mut app, _home, _sent) = fixture();
        app.apply(Update::CompactionRead(Err("fixture".into())));
        assert!(
            row(&mut app).starts_with("Not available"),
            "read failed: {}",
            row(&mut app)
        );
    }

    #[test]
    pub(super) fn esc_leaves_the_editor_for_the_list_not_the_panel() {
        let (mut app, _home, sent) = fixture();
        app.apply(read_update(&[]));
        app.handle_input(key(KeyCode::Enter));
        assert!(
            matches!(app.prompt, Some(Prompt::Settings(_))),
            "the panel opened the editor"
        );
        app.handle_input(key(KeyCode::Char('x')));
        assert!(
            row(&mut app).starts_with('x'),
            "the editor mirrors the draft: {}",
            row(&mut app)
        );
        app.handle_input(key(KeyCode::Esc));
        assert!(
            matches!(app.prompt, Some(Prompt::Settings(_))),
            "Esc leaves the panel open"
        );
        assert!(
            row(&mut app).starts_with("auto"),
            "Esc restores the row's read value: {}",
            row(&mut app)
        );
        assert!(
            !matches!(
                sent.borrow().last(),
                Some(Command::SaveCompactionSetting { .. })
            ),
            "Esc writes nothing"
        );
    }

    #[test]
    pub(super) fn a_floor_raise_the_write_answered_reports_once() {
        let (mut app, _home, _sent) = fixture();
        app.apply(Update::CompactionWrite {
            result: Ok(CompactionSetting {
                revision: "r2".into(),
                document: document(&[("prov/mod", CompactionWindowSpec::Tokens(1_000))]),
                capacity: None,
            }),
            raised: Some((1_000, 32_000)),
        });
        let live = crate::ui::render::panel::strip_escapes(&app.frame((100, 40)).live.join("\n"));
        assert!(
            live.contains("raised to the shaping floor 32000"),
            "the one-time report: {live}"
        );
        assert!(row(&mut app).starts_with("1000"), "{}", row(&mut app));
    }

    #[test]
    pub(super) fn the_row_names_why_the_saved_preference_is_not_what_runs() {
        let read = |entries: &[(&str, CompactionWindowSpec)], capacity: Option<u64>| {
            Update::CompactionRead(Ok(CompactionSetting {
                revision: "r1".into(),
                document: document(entries),
                capacity,
            }))
        };
        let (mut app, _home, _sent) = fixture();
        app.apply(read(
            &[("prov/mod", CompactionWindowSpec::Percent(4.0))],
            Some(64_000),
        ));
        assert!(
            row(&mut app).starts_with("6400 · saved 4% (raised to the floor)"),
            "{}",
            row(&mut app)
        );
        let (mut app, _home, _sent) = fixture();
        app.apply(read(
            &[("prov/mod", CompactionWindowSpec::Tokens(200_000))],
            Some(128_000),
        ));
        assert!(
            row(&mut app).starts_with("auto · saved 200000 (over capacity)"),
            "{}",
            row(&mut app)
        );
        let (mut app, _home, _sent) = fixture();
        app.apply(read(
            &[("prov/mod", CompactionWindowSpec::Percent(50.0))],
            Some(128_000),
        ));
        assert!(row(&mut app).starts_with("64000"), "{}", row(&mut app));

        let startup_ready = |window: Option<u64>, explicit: bool| {
            Update::Ready(Configuration {
                catalog_provider_id: None,
                provider_id: "prov".into(),
                model_id: "mod".into(),
                model_preferences: None,
                capability_snapshot: None,
                auto_compact_window: window,
                auto_compact_window_explicit: explicit,
            })
        };
        let (mut app, _home, _sent) = fixture();
        app.apply(startup_ready(Some(100_000), false));
        app.apply(read(
            &[("prov/mod", CompactionWindowSpec::Tokens(50_000))],
            None,
        ));
        assert!(
            row(&mut app).starts_with("100000 · saved 50000 (set at startup)"),
            "{}",
            row(&mut app)
        );
        let (mut app, _home, _sent) = fixture();
        app.apply(startup_ready(None, true));
        app.apply(read(
            &[("prov/mod", CompactionWindowSpec::Tokens(50_000))],
            None,
        ));
        assert!(
            row(&mut app).starts_with("auto · saved 50000 (set at startup)"),
            "{}",
            row(&mut app)
        );
        let (mut app, _home, _sent) = fixture();
        app.apply(startup_ready(Some(50_000), false));
        app.apply(read(
            &[("prov/mod", CompactionWindowSpec::Tokens(50_000))],
            None,
        ));
        assert!(row(&mut app).starts_with("50000"), "{}", row(&mut app));
    }

    #[test]
    pub(super) fn the_inline_edit_draws_a_caret_and_validates_before_saving() {
        for fullscreen in [false, true] {
            let (mut app, _home, sent) = fixture();
            app.fullscreen = fullscreen;
            app.apply(read_update(&[(
                "prov/mod",
                CompactionWindowSpec::Tokens(123_456),
            )]));
            let caret_of = |app: &mut App| {
                let frame = app.frame((100, 40));
                if fullscreen {
                    frame.overlay.as_ref().and_then(|overlay| overlay.cursor)
                } else {
                    frame.cursor
                }
            };
            assert_eq!(caret_of(&mut app), None, "fullscreen {fullscreen}");
            app.handle_input(key(KeyCode::Enter));
            let Some((row_at, base_col)) = caret_of(&mut app) else {
                panic!("the editor opens with a caret, fullscreen {fullscreen}");
            };
            let live =
                crate::ui::render::panel::strip_escapes(&app.frame((100, 40)).live.join("\n"));
            let panel_row = live
                .lines()
                .nth(row_at as usize)
                .unwrap_or_default()
                .to_owned();
            if !fullscreen {
                assert!(
                    panel_row.contains("Compaction window"),
                    "the caret is on the compaction row: {live}"
                );
            }
            assert!(
                row(&mut app).starts_with("123456"),
                "the draft: {}",
                row(&mut app)
            );
            app.handle_input(key(KeyCode::Home));
            let (_, home_col) = caret_of(&mut app).expect("the caret follows Home");
            assert!(home_col < base_col, "Home moves the caret left");
            app.handle_input(key(KeyCode::Char('9')));
            let (_, after_type) = caret_of(&mut app).expect("the caret follows typing");
            assert_eq!(after_type, home_col + 1, "typing advances the caret");
            assert!(
                row(&mut app).starts_with("9123456"),
                "the insert landed at the cursor: {}",
                row(&mut app)
            );
            app.handle_input(key(KeyCode::Home));
            for _ in 0..7 {
                app.handle_input(key(KeyCode::Delete));
            }
            for c in "junk".chars() {
                app.handle_input(key(KeyCode::Char(c)));
            }
            app.handle_input(key(KeyCode::Enter));
            assert!(
                !matches!(
                    sent.borrow().last(),
                    Some(Command::SaveCompactionSetting { .. })
                ),
                "an invalid value never reaches the save, fullscreen {fullscreen}"
            );
            assert!(
                caret_of(&mut app).is_some(),
                "the editor stays open on the mistake, fullscreen {fullscreen}"
            );
            assert!(
                row(&mut app).starts_with("junk"),
                "the draft survives Enter: {}",
                row(&mut app)
            );
            let text = panel_text(&mut app);
            assert!(
                text.contains("Compaction window:"),
                "the error shows under the list: {text}"
            );
            app.handle_input(key(KeyCode::Home));
            for _ in 0..4 {
                app.handle_input(key(KeyCode::Delete));
            }
            for c in "80%".chars() {
                app.handle_input(key(KeyCode::Char(c)));
            }
            assert!(
                !panel_text(&mut app).contains("Compaction window:"),
                "editing clears the answered error"
            );
            app.handle_input(key(KeyCode::Enter));
            assert!(
                matches!(
                    sent.borrow().last(),
                    Some(Command::SaveCompactionSetting {
                        entry: Some(CompactionWindowSpec::Percent(percent)),
                        ..
                    }) if *percent == 80.0
                ),
                "the corrected draft saves"
            );
            assert_eq!(
                caret_of(&mut app),
                None,
                "the caret closes with the editor, fullscreen {fullscreen}"
            );
            app.handle_input(key(KeyCode::Enter));
            let text = panel_text(&mut app);
            assert!(
                text.contains("Enter save the saved preference · Esc cancel"),
                "the editing hint: {text}"
            );
            app.handle_input(key(KeyCode::Esc));
        }
    }

    #[test]
    pub(super) fn esc_closes_the_caret_with_the_draft() {
        let (mut app, _home, sent) = fixture();
        app.apply(read_update(&[]));
        app.handle_input(key(KeyCode::Enter));
        app.handle_input(key(KeyCode::Char('5')));
        assert!(app.frame((100, 40)).cursor.is_some(), "editing has a caret");
        app.handle_input(key(KeyCode::Esc));
        assert!(
            app.frame((100, 40)).cursor.is_none(),
            "Esc closes the caret"
        );
        assert!(
            matches!(app.prompt, Some(Prompt::Settings(_))),
            "the panel stays open"
        );
        assert!(
            !matches!(
                sent.borrow().last(),
                Some(Command::SaveCompactionSetting { .. })
            ),
            "Esc writes nothing"
        );
    }

    #[test]
    pub(super) fn a_model_switch_discards_the_draft_and_reverts_the_row() {
        let (mut app, _home, sent) = fixture();
        app.apply(read_update(&[(
            "prov/mod",
            CompactionWindowSpec::Tokens(123_456),
        )]));
        app.handle_input(key(KeyCode::Enter));
        for c in "999".chars() {
            app.handle_input(key(KeyCode::Char(c)));
        }
        app.apply(Update::Ready(Configuration {
            catalog_provider_id: None,
            provider_id: "prov".into(),
            model_id: "other".into(),
            model_preferences: None,
            capability_snapshot: None,
            auto_compact_window: None,
            auto_compact_window_explicit: false,
        }));
        assert!(
            app.frame((100, 40)).cursor.is_none(),
            "the caret closes with the discarded draft"
        );
        assert!(
            row(&mut app).starts_with("Not available"),
            "the new model reads fresh rather than showing the draft: {}",
            row(&mut app)
        );
        app.handle_input(key(KeyCode::Esc));
        assert!(
            !sent
                .borrow()
                .iter()
                .any(|command| matches!(command, Command::SaveCompactionSetting { .. })),
            "no save carried the discarded draft"
        );
    }

    #[test]
    pub(super) fn a_closed_panel_switch_retires_the_cache_for_the_reopen() {
        let (mut app, _home, _sent) = fixture();
        app.apply(Update::CompactionRead(Ok(CompactionSetting {
            revision: "r1".into(),
            document: document(&[("prov/mod", CompactionWindowSpec::Tokens(50_000))]),
            capacity: Some(64_000),
        })));
        assert!(row(&mut app).starts_with("50000"), "{}", row(&mut app));
        app.prompt = None;
        app.apply(Update::Ready(Configuration {
            catalog_provider_id: None,
            provider_id: "prov".into(),
            model_id: "other".into(),
            model_preferences: None,
            capability_snapshot: None,
            auto_compact_window: None,
            auto_compact_window_explicit: false,
        }));
        app.run_command("settings", "");
        assert!(
            row(&mut app).starts_with("Not available"),
            "the reopened row reads fresh for the new model: {}",
            row(&mut app)
        );
        app.apply(Update::CompactionRead(Ok(CompactionSetting {
            revision: "r2".into(),
            document: document(&[("prov/other", CompactionWindowSpec::Tokens(30_000))]),
            capacity: Some(100_000),
        })));
        assert!(
            row(&mut app).starts_with("30000"),
            "the new model's own read paints its value: {}",
            row(&mut app)
        );
    }

    #[test]
    pub(super) fn a_same_model_ready_recomputes_the_row_and_keeps_the_draft() {
        let ready = |window: Option<u64>, explicit: bool| {
            Update::Ready(Configuration {
                catalog_provider_id: None,
                provider_id: "prov".into(),
                model_id: "mod".into(),
                model_preferences: None,
                capability_snapshot: None,
                auto_compact_window: window,
                auto_compact_window_explicit: explicit,
            })
        };
        let (mut app, _home, sent) = fixture();
        app.apply(Update::CompactionRead(Ok(CompactionSetting {
            revision: "r1".into(),
            document: document(&[("prov/mod", CompactionWindowSpec::Tokens(50_000))]),
            capacity: None,
        })));
        assert!(row(&mut app).starts_with("50000"), "{}", row(&mut app));
        sent.borrow_mut().clear();
        app.apply(ready(Some(64_000), false));
        assert!(
            row(&mut app).starts_with("64000 · saved 50000 (set at startup)"),
            "the adoption repaints the open row: {}",
            row(&mut app)
        );
        assert!(
            matches!(sent.borrow().last(), Some(Command::ReadCompactionSetting)),
            "the row re-reads: the capacity snapshot may have moved with the model"
        );
        let (mut app, _home, sent) = fixture();
        app.apply(ready(Some(64_000), false));
        app.apply(Update::CompactionRead(Ok(CompactionSetting {
            revision: "r1".into(),
            document: document(&[("prov/mod", CompactionWindowSpec::Tokens(50_000))]),
            capacity: None,
        })));
        app.handle_input(key(KeyCode::Enter));
        for c in "9".chars() {
            app.handle_input(key(KeyCode::Char(c)));
        }
        assert!(app.frame((100, 40)).cursor.is_some(), "editing has a caret");
        sent.borrow_mut().clear();
        app.apply(ready(None, true));
        assert!(
            app.frame((100, 40)).cursor.is_some(),
            "the same model keeps the draft"
        );
        assert!(
            matches!(sent.borrow().last(), Some(Command::ReadCompactionSetting)),
            "the row re-reads on the adoption"
        );
        app.apply(Update::CompactionRead(Ok(CompactionSetting {
            revision: "r2".into(),
            document: document(&[("prov/mod", CompactionWindowSpec::Tokens(50_000))]),
            capacity: None,
        })));
        app.handle_input(key(KeyCode::Esc));
        assert!(
            row(&mut app).starts_with("auto · saved 50000 (set at startup)"),
            "the explicit auto reaches the row: {}",
            row(&mut app)
        );
    }

    #[test]
    pub(super) fn a_failed_read_disables_editing_until_a_read_recovers() {
        let (mut app, _home, sent) = fixture();
        app.apply(read_update(&[(
            "prov/mod",
            CompactionWindowSpec::Tokens(50_000),
        )]));
        assert!(
            row(&mut app).starts_with("50000"),
            "the read value: {}",
            row(&mut app)
        );
        app.apply(Update::CompactionRead(Err("daemon gone".into())));
        assert!(
            row(&mut app).starts_with("Not available"),
            "the failure reads like every unreadable row: {}",
            row(&mut app)
        );
        let text = panel_text(&mut app);
        assert!(
            text.contains("↑↓ move · Esc close"),
            "the hint stops offering the edit: {text}"
        );
        app.handle_input(key(KeyCode::Enter));
        assert!(
            app.frame((100, 40)).cursor.is_none(),
            "editing is refused: no caret"
        );
        app.handle_input(key(KeyCode::Enter));
        assert!(
            !sent
                .borrow()
                .iter()
                .any(|command| matches!(command, Command::SaveCompactionSetting { .. })),
            "editing is refused: nothing saves"
        );
        app.apply(Update::CompactionRead(Ok(CompactionSetting {
            revision: "r3".into(),
            document: document(&[("prov/mod", CompactionWindowSpec::Tokens(50_000))]),
            capacity: None,
        })));
        assert!(
            row(&mut app).starts_with("50000"),
            "the recovery reads fresh: {}",
            row(&mut app)
        );
        let text = panel_text(&mut app);
        assert!(
            text.contains("Enter edit · r reset"),
            "the hint offers the edit again: {text}"
        );
        app.handle_input(key(KeyCode::Enter));
        assert!(
            app.frame((100, 40)).cursor.is_some(),
            "editing is restored: the caret is back"
        );
    }

    #[test]
    pub(super) fn a_narrow_terminal_scrolls_the_draft_with_a_visible_caret() {
        let (mut app, _home, _sent) = fixture();
        app.apply(read_update(&[(
            "prov/mod",
            CompactionWindowSpec::Tokens(400_000),
        )]));
        app.handle_input(key(KeyCode::Enter));
        for c in "abcdef".chars() {
            app.handle_input(key(KeyCode::Char(c)));
        }
        let frame = app.frame((40, 40));
        let Some((row_at, column)) = frame.cursor else {
            panic!("the caret still shows in a narrow frame");
        };
        assert!(column < 40, "the caret stays inside the frame: {column}");
        let live = crate::ui::render::panel::strip_escapes(&frame.live.join("\n"));
        let line = live.lines().nth(row_at as usize).unwrap_or_default();
        assert!(
            line.contains("Compaction") && line.contains("def"),
            "the caret is on the compaction row whose narrow draft scrolls: {live}"
        );
    }

    #[test]
    pub(super) fn a_refused_write_keeps_the_row_editable_on_its_read_value() {
        let (mut app, _home, _sent) = fixture();
        app.apply(read_update(&[(
            "prov/mod",
            CompactionWindowSpec::Tokens(50_000),
        )]));
        app.apply(Update::CompactionWrite {
            result: Err("revision conflict".into()),
            raised: None,
        });
        assert!(
            row(&mut app).starts_with("50000"),
            "the refusal changes no display: {}",
            row(&mut app)
        );
        let live = crate::ui::render::panel::strip_escapes(&app.frame((100, 40)).live.join("\n"));
        assert!(
            live.contains("Compaction window: revision conflict"),
            "the refusal is reported: {live}"
        );
        app.handle_input(key(KeyCode::Enter));
        assert!(
            app.frame((100, 40)).cursor.is_some(),
            "editing stays open to the value the row read"
        );
        assert!(
            row(&mut app).starts_with("50000"),
            "the editor drafts from the read value: {}",
            row(&mut app)
        );
    }
}

#[test]
pub(super) fn settings_prompt_rows_show_origin_and_edit_or_reset() {
    use crate::ui::render::panel::strip_escapes;

    let home = tempfile::tempdir().unwrap();
    let theme = test_theme();
    let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let mut app = App::new(
        Box::new(Recorder(sent.clone())),
        MarkdownRenderer::new(&theme),
        theme.palette.clone(),
        home.path().to_path_buf(),
        "/work".into(),
    );
    let key = |code| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, Modifiers::NONE));
    app.apply(Update::PromptSettings {
        result: Ok(PromptSetting {
            revision: "r1".into(),
            document: serde_json::json!({"summary": "S"}),
        }),
        field: None,
        request: None,
    });
    app.run_command("settings", "");
    let live = strip_escapes(&app.frame((100, 40)).live.join("\n"));
    for row in ["Base prompt", "Compaction prompt", "Skills instructions"] {
        assert!(live.contains(row), "{row} is missing: {live}");
    }
    assert!(live.contains("custom"), "{live}");
    for _ in 0..10 {
        app.handle_input(key(KeyCode::Down));
    }
    assert!(matches!(
        app.handle_input(key(KeyCode::Enter)),
        Outcome::EditPrompt {
            field: PromptField::Base,
            ..
        }
    ));
    app.handle_input(key(KeyCode::Down));
    app.handle_input(key(KeyCode::Char('r')));
    assert!(matches!(
        sent.borrow().last(),
        Some(Command::ResetPromptSetting {
            field: PromptField::Summary,
            ..
        })
    ));
}

#[test]
pub(super) fn a_read_or_unrelated_reply_leaves_a_pending_prompt_alone() {
    let home = tempfile::tempdir().unwrap();
    let theme = test_theme();
    let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let mut app = App::new(
        Box::new(Recorder(sent)),
        MarkdownRenderer::new(&theme),
        theme.palette.clone(),
        home.path().to_path_buf(),
        "/work".into(),
    );
    let draft = editor::Draft::open_text(home.path(), "base", "md", "draft").unwrap();
    let path = draft.path().to_path_buf();
    app.pending_prompt = Some(PendingPrompt {
        request: 7,
        field: PromptField::Base,
        draft: Some(draft),
    });
    app.apply(Update::PromptSettings {
        result: Ok(PromptSetting {
            revision: "r2".into(),
            document: serde_json::json!({}),
        }),
        field: None,
        request: None,
    });
    assert!(app.pending_prompt.is_some(), "a read settled the write");
    assert!(path.exists(), "a read removed the draft");
    app.apply(Update::PromptSettings {
        result: Ok(PromptSetting {
            revision: "r3".into(),
            document: serde_json::json!({}),
        }),
        field: Some(PromptField::Base),
        request: Some(6),
    });
    assert!(app.pending_prompt.is_some(), "another write settled it");
    assert!(path.exists(), "another write removed the draft");
}

#[test]
pub(super) fn a_reset_is_serialized_with_a_later_edit() {
    let home = tempfile::tempdir().unwrap();
    let theme = test_theme();
    let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let mut app = App::new(
        Box::new(Recorder(sent.clone())),
        MarkdownRenderer::new(&theme),
        theme.palette.clone(),
        home.path().to_path_buf(),
        "/work".into(),
    );
    app.prompt_setting = Some(PromptSetting {
        revision: "r1".into(),
        document: serde_json::json!({"summary": "S"}),
    });
    let _ = app.apply_effect(Effect::ResetPrompt(PromptField::Summary));
    assert!(
        app.pending_prompt.is_some(),
        "reset did not occupy the slot"
    );
    assert!(matches!(
        sent.borrow().last(),
        Some(Command::ResetPromptSetting {
            field: PromptField::Summary,
            ..
        })
    ));
    assert!(matches!(
        app.apply_effect(Effect::EditPrompt(PromptField::Summary)),
        Outcome::Continue
    ));
}

#[test]
pub(super) fn settings_skills_row_shows_the_warning_before_enter() {
    use crate::ui::render::panel::strip_escapes;

    let mut drawn = Drawn::new((100, 40), None, true);
    let key = |code| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, Modifiers::NONE));
    drawn.app.apply(Update::PromptSettings {
        result: Ok(PromptSetting {
            revision: "r1".into(),
            document: serde_json::json!({}),
        }),
        field: None,
        request: None,
    });
    drawn.app.run_command("settings", "");
    for _ in 0..12 {
        drawn.app.handle_input(key(KeyCode::Down));
    }
    let live = strip_escapes(&drawn.app.frame((100, 40)).live.join("\n"));
    assert!(live.contains("skill tool and list stay"), "{live}");
}

#[test]
pub(super) fn a_failed_suggestion_read_shows_no_value() {
    let home = tempfile::tempdir().unwrap();
    let theme = test_theme();
    let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let mut app = App::new(
        Box::new(Recorder(sent)),
        MarkdownRenderer::new(&theme),
        theme.palette.clone(),
        home.path().to_path_buf(),
        "/work".into(),
    );
    app.apply(Update::SuggestionMethods(true));
    app.run_command("settings", "");
    app.apply(Update::SuggestionSetting(Err(
        "prompt suggestion settings: missing field `maxChars`".into(),
    )));
    let live = crate::ui::render::panel::strip_escapes(&app.frame((100, 40)).live.join("\n"));
    let row = live
        .lines()
        .find(|line| line.contains('│') && line.contains("Prompt suggestion"))
        .expect("the switch's row");
    assert!(
        row.contains(t("Not available")),
        "the row shows a value: {row}"
    );
}

#[test]
pub(super) fn the_command_sandbox_switches_apply_on_the_permissions_page() {
    use crate::model::session::{ExecutionSnapshot, SandboxBackend};
    use crate::ui::render::panel::strip_escapes;
    use dim_agent_types::{PermissionPolicy, PermissionPreset};

    let execution = |revision: &str, sandbox, network| {
        Update::Isolation(Ok(ExecutionSnapshot {
            revision: revision.into(),
            sandbox,
            network,
        }))
    };
    let mode = |preset| {
        Update::Permissions(Ok(PermissionPolicy {
            preset,
            ..Default::default()
        }))
    };
    for from_settings in [false, true] {
        let mut drawn = Drawn::new((112, 40), None, true);
        let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        drawn.app.host = Box::new(Recorder(sent.clone()));
        drawn.app.command_boundary.computer = from_settings.then(|| "workstation".into());
        let render = |drawn: &mut Drawn| {
            let frame = drawn.app.frame((112, 40));
            frame
                .overlay
                .as_ref()
                .map_or(&frame.live, |overlay| &overlay.rows)
                .iter()
                .map(|row| strip_escapes(row))
                .collect::<Vec<_>>()
                .join("\n")
                .replace('│', " ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        };
        let saves = || {
            sent.borrow()
                .iter()
                .filter_map(|command| match command {
                    Command::SaveIsolation {
                        expected_revision,
                        sandbox,
                        network,
                    } => Some((expected_revision.clone(), *sandbox, *network)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        if from_settings {
            drawn.app.open_settings(Setting::Isolation);
            drawn.key(KeyCode::Enter);
        } else {
            typed(&mut drawn.app, "/permissions");
            drawn.key(KeyCode::Enter);
            for _ in 0..3 {
                drawn.key(KeyCode::Down);
            }
        }
        assert!(matches!(sent.borrow().last(), Some(Command::ReadIsolation)));
        let loading = render(&mut drawn);
        assert!(loading.contains("Sandbox Not available"), "{loading}");
        drawn.key(KeyCode::Enter);
        assert_eq!(saves(), []);

        drawn.app.apply(execution("r1", true, true));
        let open = render(&mut drawn);
        let scope = if from_settings {
            "all sessions on workstation"
        } else {
            "all sessions on this computer"
        };
        assert!(open.contains(scope), "{open}");
        assert!(open.contains("Sandbox On"), "{open}");
        assert!(open.contains("Network access On"), "{open}");
        assert!(open.contains("can use the network."), "{open}");

        drawn.key(KeyCode::Enter);
        drawn.key(KeyCode::Enter);
        assert_eq!(
            saves(),
            [("r1".into(), false, true)],
            "a second press waits for the first save"
        );
        drawn.app.apply(execution("r2", false, true));
        let off = render(&mut drawn);
        assert!(off.contains("Sandbox Off"), "{off}");
        assert!(off.contains("Not used while the sandbox is off"), "{off}");
        assert!(
            off.contains("only file tools stay in the workspace"),
            "{off}"
        );
        drawn.key(KeyCode::Down);
        drawn.key(KeyCode::Enter);
        assert_eq!(
            saves().len(),
            1,
            "the network has no effect without a sandbox"
        );

        drawn.key(KeyCode::Up);
        drawn.key(KeyCode::Enter);
        drawn
            .app
            .apply(Update::Isolation(Err("disk is full".into())));
        let failed = render(&mut drawn);
        assert!(failed.contains("disk is full"), "{failed}");
        assert!(failed.contains("Sandbox Off"), "{failed}");
        drawn.key(KeyCode::Enter);
        drawn.app.apply(execution("r3", true, true));
        assert!(!render(&mut drawn).contains("disk is full"));
        drawn.key(KeyCode::Down);
        drawn.key(KeyCode::Enter);
        assert_eq!(
            saves()[1..],
            [
                ("r2".into(), true, true),
                ("r2".into(), true, true),
                ("r3".into(), true, false)
            ]
        );
        drawn.app.apply(execution("r4", true, false));
        assert!(render(&mut drawn).contains("have no network."));

        drawn.app.apply(mode(PermissionPreset::FullAccess));
        let reports = |strict_workspace| {
            Update::IsolationBackend(Ok(SandboxBackend {
                unavailable: None,
                write_only: None,
                strict_workspace,
            }))
        };
        drawn.app.apply(reports(None));
        let unknown = render(&mut drawn);
        assert!(unknown.contains("unless this server confines"), "{unknown}");
        assert!(!unknown.contains("Not used"), "{unknown}");
        drawn.app.apply(reports(Some(false)));
        let full = render(&mut drawn);
        assert_eq!(full.matches("Not used in Full access").count(), 2, "{full}");
        drawn.key(KeyCode::Enter);
        assert_eq!(saves().len(), 4, "Full access leaves the switches alone");

        drawn.app.apply(mode(PermissionPreset::WorkspaceWrite));
        drawn.app.apply(Update::IsolationBackend(Ok(SandboxBackend {
            unavailable: Some("bubblewrap not found".into()),
            write_only: None,
            strict_workspace: Some(false),
        })));
        assert!(render(&mut drawn).contains("bubblewrap not found"));
        drawn.key(KeyCode::Up);
        drawn.key(KeyCode::Enter);
        assert_eq!(
            saves().last(),
            Some(&("r4".into(), false, false)),
            "the sandbox can be turned off without a backend"
        );

        drawn.key(KeyCode::Down);
        drawn.key(KeyCode::Down);
        drawn.key(KeyCode::Enter);
        assert!(matches!(drawn.app.prompt, Some(Prompt::Management(_))));
        drawn
            .app
            .apply(Update::Isolation(Err("disk is full".into())));
        drawn.key(KeyCode::Esc);
        let returned = render(&mut drawn);
        assert!(returned.contains("disk is full"), "{returned}");
        drawn.key(KeyCode::Up);
        drawn.key(KeyCode::Up);
        let before = saves().len();
        drawn.key(KeyCode::Enter);
        assert_eq!(
            saves().len(),
            before + 1,
            "a settled save unlocks the switch"
        );
        drawn.app.apply(execution("r5", true, false));

        drawn.app.apply(mode(PermissionPreset::FullAccess));
        drawn.app.apply(Update::IsolationBackend(Ok(SandboxBackend {
            unavailable: None,
            write_only: None,
            strict_workspace: Some(true),
        })));
        let strict = render(&mut drawn);
        assert!(strict.contains("in every mode."), "{strict}");
        assert!(strict.contains("Network access Off"), "{strict}");
        assert!(!strict.contains("Not used"), "{strict}");
        assert!(strict.contains("in every mode on this server"), "{strict}");
        drawn.key(KeyCode::Up);
        let focused = render(&mut drawn);
        assert!(focused.contains("Enter keep mode"), "{focused}");
        assert!(focused.contains("in every mode."), "{focused}");
        assert!(!focused.contains("without a sandbox"), "{focused}");
        assert!(!focused.contains("no local sandbox"), "{focused}");
        drawn.key(KeyCode::Down);
        drawn.app.apply(execution("r6", false, false));
        let open = render(&mut drawn);
        assert!(open.contains("commands run without a sandbox."), "{open}");
        assert!(!open.contains("only file tools"), "{open}");
        drawn.app.apply(execution("r7", true, false));
        assert_eq!(
            drawn
                .app
                .command_boundary
                .warning(PermissionPreset::FullAccess),
            Some("No network")
        );
        drawn.key(KeyCode::Esc);
        if from_settings {
            assert!(matches!(drawn.app.prompt, Some(Prompt::Settings(_))));
        } else {
            assert!(drawn.app.prompt.is_none());
        }
    }
}

#[test]
pub(super) fn permissions_panel_updates_backend_status_across_network_toggles_while_open() {
    use crate::model::session::{ExecutionSnapshot, SandboxBackend};
    use crate::ui::render::panel::strip_escapes;
    use dim_agent_types::{PermissionPolicy, PermissionPreset};

    let mut drawn = Drawn::new((112, 40), None, true);
    let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    drawn.app.host = Box::new(Recorder(sent.clone()));
    let render = |drawn: &mut Drawn| {
        let frame = drawn.app.frame((112, 40));
        frame
            .overlay
            .as_ref()
            .map_or(&frame.live, |overlay| &overlay.rows)
            .iter()
            .map(|row| strip_escapes(row))
            .collect::<Vec<_>>()
            .join("\n")
            .replace('│', " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };

    drawn.app.apply(Update::Permissions(Ok(PermissionPolicy {
        preset: PermissionPreset::WorkspaceWrite,
        ..Default::default()
    })));
    typed(&mut drawn.app, "/permissions");
    drawn.key(KeyCode::Enter);
    for _ in 0..4 {
        drawn.key(KeyCode::Down);
    }
    drawn.app.apply(Update::IsolationBackend(Ok(SandboxBackend {
        unavailable: Some("offline --unshare-net probe failed".into()),
        write_only: None,
        strict_workspace: Some(false),
    })));
    drawn.app.apply(Update::Isolation(Ok(ExecutionSnapshot {
        revision: "r1".into(),
        sandbox: true,
        network: false,
    })));
    let initial = render(&mut drawn);
    assert!(initial.contains("Network access Off"), "{initial}");
    assert!(
        initial.contains("offline --unshare-net probe failed"),
        "{initial}"
    );

    drawn.key(KeyCode::Enter);
    assert!(matches!(
        sent.borrow().last(),
        Some(Command::SaveIsolation {
            expected_revision,
            sandbox: true,
            network: true,
        }) if expected_revision == "r1"
    ));
    drawn.app.apply(Update::IsolationBackend(Ok(SandboxBackend {
        unavailable: None,
        write_only: None,
        strict_workspace: Some(false),
    })));
    drawn.app.apply(Update::Isolation(Ok(ExecutionSnapshot {
        revision: "r2".into(),
        sandbox: true,
        network: true,
    })));
    let online = render(&mut drawn);
    assert!(online.contains("Network access On"), "{online}");
    assert!(online.contains("can use the network."), "{online}");
    assert!(
        !online.contains("offline --unshare-net probe failed"),
        "{online}"
    );

    drawn.key(KeyCode::Enter);
    assert!(matches!(
        sent.borrow().last(),
        Some(Command::SaveIsolation {
            expected_revision,
            sandbox: true,
            network: false,
        }) if expected_revision == "r2"
    ));
    drawn.app.apply(Update::IsolationBackend(Ok(SandboxBackend {
        unavailable: Some("offline --unshare-net probe failed".into()),
        write_only: None,
        strict_workspace: Some(false),
    })));
    drawn.app.apply(Update::Isolation(Ok(ExecutionSnapshot {
        revision: "r3".into(),
        sandbox: true,
        network: false,
    })));
    let offline = render(&mut drawn);
    assert!(offline.contains("Network access Off"), "{offline}");
    assert!(
        offline.contains("offline --unshare-net probe failed"),
        "{offline}"
    );
    assert!(!offline.contains("have no network."), "{offline}");
}

#[test]
pub(super) fn a_server_without_auto_review_shows_it_unavailable() {
    use crate::ui::render::panel::strip_escapes;

    let mut drawn = Drawn::new((112, 40), None, true);
    let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    drawn.app.host = Box::new(Recorder(sent.clone()));
    drawn.app.apply(Update::AutoReviewSupported(false));
    typed(&mut drawn.app, "/permissions");
    drawn.key(KeyCode::Enter);
    drawn.key(KeyCode::Down);
    let frame = drawn.app.frame((112, 40));
    let panel = strip_escapes(
        &frame
            .overlay
            .as_ref()
            .map_or(&frame.live, |overlay| &overlay.rows)
            .join("\n"),
    );
    assert!(
        panel
            .lines()
            .any(|row| row.contains("( ) Auto review") && row.contains("Not available")),
        "{panel}"
    );
    assert!(panel.contains("too old for Auto review"), "{panel}");
    drawn.key(KeyCode::Enter);
    assert!(
        !sent
            .borrow()
            .iter()
            .any(|command| matches!(command, Command::SetPermission { .. }))
    );
}

#[test]
pub(super) fn permissions_focus_tracks_hints_and_survives_policy_updates_and_submenus() {
    use crate::ui::render::panel::strip_escapes;
    use dim_agent_types::{PermissionPolicy, PermissionPreset};

    for fullscreen in [false, true] {
        for size in [(100, 32), (40, 24), (32, 12)] {
            let action_hint = |text: &str, action: &str| {
                let hint = if size.1 >= 24 { action } else { "Esc close" };
                assert!(text.contains(hint), "{hint} is missing: {text}");
            };
            for from_settings in [false, true] {
                let mut drawn = Drawn::new(size, None, true);
                drawn.app.fullscreen = fullscreen;
                let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
                drawn.app.host = Box::new(Recorder(sent.clone()));
                if from_settings {
                    drawn.app.open_settings(Setting::Permission);
                    drawn.key(KeyCode::Enter);
                } else {
                    typed(&mut drawn.app, "/permissions");
                    drawn.key(KeyCode::Enter);
                }
                let render = |drawn: &mut Drawn| {
                    let frame = drawn.app.frame(size);
                    frame
                        .overlay
                        .as_ref()
                        .map_or(&frame.live, |overlay| &overlay.rows)
                        .iter()
                        .map(|row| strip_escapes(row))
                        .collect::<Vec<_>>()
                        .join("\n")
                        .replace('│', " ")
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                };
                let initial = render(&mut drawn);
                assert!(initial.contains("(*) Workspace write"), "{initial}");
                action_hint(&initial, "Enter keep mode");
                if size.0 == 100 {
                    assert!(initial.contains("Permission mode"));
                    assert!(initial.contains("Related settings"));
                }
                assert!(!initial.contains("This session"));
                assert!(!initial.contains("All sessions"));
                if size.1 >= 24 {
                    assert!(initial.contains("Current session; remembered for new sessions."));
                }
                drawn.key(KeyCode::Home);
                drawn.key(KeyCode::Up);
                let read_only = render(&mut drawn);
                action_hint(&read_only, "Enter use mode");
                if size.1 >= 24 {
                    assert!(read_only.contains("Writes and commands"));
                    assert!(read_only.contains("denied;"));
                    assert!(read_only.contains("external reads may"));
                    assert!(!read_only.contains("Workspace writes allowed;"));
                    assert_eq!(read_only.matches("Hint:").count(), 1);
                }
                drawn.key(KeyCode::Tab);
                action_hint(&render(&mut drawn), "Enter keep mode");
                drawn.key(KeyCode::Down);
                action_hint(&render(&mut drawn), "Enter use mode");
                drawn.key(KeyCode::Down);
                let full = render(&mut drawn);
                action_hint(&full, "Enter use mode");
                drawn.app.apply(Update::Permissions(Ok(PermissionPolicy {
                    preset: PermissionPreset::FullAccess,
                    ..Default::default()
                })));
                let refreshed = render(&mut drawn);
                assert!(refreshed.contains("(*) Full access"), "{refreshed}");
                action_hint(&refreshed, "Enter keep mode");
                if size.1 >= 24 {
                    assert!(refreshed.contains("Files and commands run"));
                    assert!(!refreshed.contains("Writes and commands denied;"));
                }
                drawn.key(KeyCode::Down);
                action_hint(&render(&mut drawn), "Enter switch");
                drawn.key(KeyCode::Down);
                drawn.key(KeyCode::Down);
                let rules = render(&mut drawn);
                assert!(rules.contains("Command rules"), "{rules}");
                action_hint(&rules, "Enter open");
                if size.1 >= 24 {
                    assert!(rules.contains("User-wide command rules."));
                    assert!(!rules.contains("Files and commands run"));
                }
                drawn.app.apply(Update::Permissions(Ok(PermissionPolicy {
                    preset: PermissionPreset::WorkspaceWrite,
                    ..Default::default()
                })));
                let refreshed = render(&mut drawn);
                action_hint(&refreshed, "Enter open");
                if size.1 >= 24 {
                    assert!(refreshed.contains("User-wide command rules."));
                }
                if size.0 == 100 {
                    assert!(refreshed.contains("(*) Workspace write"), "{refreshed}");
                }
                drawn.key(KeyCode::Enter);
                assert!(matches!(
                    sent.borrow().last(),
                    Some(Command::Management(ManagementRequest {
                        area: Area::Permissions,
                        action: ManagementAction::List,
                    }))
                ));
                drawn.app.apply(Update::Permissions(Ok(PermissionPolicy {
                    preset: PermissionPreset::ReadOnly,
                    ..Default::default()
                })));
                drawn.key(KeyCode::Esc);
                let returned = render(&mut drawn);
                action_hint(&returned, "Enter open");
                drawn.key(KeyCode::Enter);
                assert!(matches!(drawn.app.prompt, Some(Prompt::Management(_))));
                drawn.key(KeyCode::Esc);
                drawn.key(KeyCode::End);
                drawn.key(KeyCode::BackTab);
                drawn.key(KeyCode::Tab);
                let review = render(&mut drawn);
                assert!(review.contains("Auto-review model"), "{review}");
                action_hint(&review, "Enter open");
                drawn.key(KeyCode::Enter);
                assert!(matches!(drawn.app.prompt, Some(Prompt::AutoReview(_))));
                drawn.key(KeyCode::Esc);
                let returned = render(&mut drawn);
                action_hint(&returned, "Enter open");
                drawn.key(KeyCode::Esc);
                if from_settings {
                    assert!(matches!(drawn.app.prompt, Some(Prompt::Settings(_))));
                } else {
                    assert!(drawn.app.prompt.is_none());
                }
                assert!(!sent.borrow().iter().any(|command| matches!(
                    command,
                    Command::SetPermission { .. } | Command::SaveIsolation { .. }
                )));
            }
        }
    }
}

mod fullscreen_wheel {
    use super::*;
    use crate::ui::render::testterm::Emu;

    const SIZE: (u16, u16) = (90, 24);
    const UP: &str = "\x1b[<64;5;5M";
    const DOWN: &str = "\x1b[<65;5;5M";
    const IDLE: Duration = Duration::from_millis(20);

    fn frames(app: App, input: &[(Duration, &str)]) -> Vec<Vec<String>> {
        scripted_frames(app, SIZE, Duration::from_micros(1050), input)
    }

    fn scripted_frames(
        app: App,
        size: (u16, u16),
        event_cost: Duration,
        input: &[(Duration, &str)],
    ) -> Vec<Vec<String>> {
        let reads = input
            .iter()
            .map(|(delay, bytes)| (*delay, bytes.as_bytes().to_vec()))
            .chain([(IDLE, Vec::new())]);
        let (terminal, writes) = Terminal::scripted(size, event_cost, reads);
        let (update, _) = tokio::sync::oneshot::channel();
        assert_eq!(
            run_loop(
                app,
                terminal,
                Screen::new(size, true),
                ProgressBar::from_env(&Default::default(), false),
                test_theme(),
                update,
                true,
            ),
            crate::ui::terminal::EXIT_TERMINAL_LOST
        );
        let mut emu = Emu::new(size.0.into(), size.1.into());
        let mut frames = Vec::new();
        for bytes in writes {
            let before = emu.sync_blocks;
            emu.feed(&bytes);
            if emu.sync_blocks > before {
                frames.push(emu.rows_text());
            }
        }
        frames
    }

    fn transcript_app() -> (App, tempfile::TempDir) {
        let (mut app, home) = status_app("local", "fixture-model", None);
        app.fullscreen = true;
        app.composer.push_history("old draft");
        app.apply(Update::Snapshot(Box::new(ViewSnapshot {
            session_id: "s1".into(),
            rows: window_rows(3 * HISTORY_WINDOW),
            focus: "main".into(),
            history_complete: true,
            ..ViewSnapshot::default()
        })));
        app.awaiting_window = true;
        assert!(app.arm_window());
        assert_eq!(app.history_floor, 2 * HISTORY_WINDOW);
        (app, home)
    }

    fn transcript(input: &[(Duration, &str)]) -> Vec<Vec<String>> {
        let (app, _home) = transcript_app();
        frames(app, input)
    }

    fn tasks(selected: usize, input: &[(Duration, &str)]) -> Vec<Vec<String>> {
        let (mut app, _home) = status_app("local", "fixture-model", None);
        app.fullscreen = true;
        let snapshot = ViewSnapshot {
            session_id: "s1".into(),
            tasks: (0..50)
                .map(|i| {
                    let mut task = finished(
                        background_task(&i.to_string(), &format!("task-{i:02}")),
                        TaskOutcome::Completed,
                    );
                    task.finished.as_mut().unwrap().text = (0..60)
                        .map(|n| format!("output-{i:02} line {n:02}"))
                        .collect::<Vec<_>>()
                        .join("\n");
                    task
                })
                .collect(),
            ..ViewSnapshot::default()
        };
        let panel = TasksPanel::new(&snapshot, Some(&selected.to_string()));
        app.apply(Update::Snapshot(Box::new(snapshot)));
        app.prompt = Some(Prompt::Tasks(panel));
        frames(app, input)
    }

    #[test]
    fn closing_the_menu_routes_the_next_wheel_to_the_transcript() {
        let frames = transcript(&[(IDLE, "/"), (IDLE, &format!("\x1b{UP}"))]);
        let scrolled = transcript(&[(IDLE, UP)]);
        assert_ne!(scrolled.first(), scrolled.last());
        assert_eq!(frames.last(), scrolled.last());
    }

    #[test]
    fn opening_the_menu_routes_the_next_wheel_to_its_selection() {
        let frames = transcript(&[(IDLE, &format!("\x10{DOWN}"))]);
        let separate = transcript(&[(IDLE, "\x10"), (IDLE, DOWN)]);
        assert_eq!(separate.len(), 3);
        assert_eq!(frames, separate);
    }

    #[test]
    fn clicking_the_last_row_after_scrolling_opens_the_new_task() {
        let first = tasks(0, &[]).pop().unwrap();
        let (row, line) = first
            .iter()
            .enumerate()
            .rev()
            .find(|(_, text)| text.contains("task-"))
            .unwrap();
        let (prefix, id) = line.split_once("task-").unwrap();
        let selected = id[..2].parse::<usize>().unwrap();
        let x = display_width(prefix) + 1;
        let y = row + 1;
        let bytes = format!("{DOWN}\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m");
        for delay in [IDLE, Duration::ZERO] {
            let frames = tasks(selected, &[(delay, &bytes)]);
            let text = frames.last().unwrap().join("\n");
            assert!(
                text.contains(&format!("output-{:02}", selected + 1)),
                "{text}"
            );
            assert!(frames[1][row].contains(&format!("task-{:02}", selected + 1)));
        }
    }

    #[test]
    fn a_long_dialog_clamps_before_the_next_reversal() {
        let top = [(IDLE, "\r"), (IDLE, "\x1b[H")];
        let mut separate = top.to_vec();
        separate.push((IDLE, DOWN));
        let expected = tasks(0, &separate);
        assert!(expected.last().unwrap().join("\n").contains("line 01"));
        let together = format!("{UP}{DOWN}");
        assert_eq!(
            tasks(0, &[top[0], top[1], (IDLE, &together)]).last(),
            expected.last()
        );
    }

    fn page_then(next: &str) {
        let home = (IDLE, "\x1b[H");
        let separate = transcript(&[home, (IDLE, UP), (IDLE, next)]);
        let frames = transcript(&[home, (IDLE, &format!("{UP}{next}"))]);
        assert_eq!(frames.last(), separate.last());
    }

    #[test]
    fn end_after_paging_follows_the_bottom() {
        page_then("\x1b[F");
    }

    #[test]
    fn reversing_after_paging_moves_down_one_row() {
        page_then(DOWN);
    }

    #[test]
    fn a_second_up_after_paging_does_not_skip_a_page() {
        page_then(UP);
    }

    #[test]
    fn ready_reports_share_one_frame_until_a_key() {
        let reports = UP.repeat(3);
        let scrolled = transcript(&[(IDLE, &reports)]);
        assert_eq!(scrolled.len(), 2);
        assert_eq!(scrolled[0][..8], scrolled[1][3..11]);
        let mixed = transcript(&[(IDLE, &format!("{reports}\x1b[F{UP}"))]);
        assert_eq!(&mixed[..2], &scrolled);
        assert_eq!(mixed.last(), transcript(&[(IDLE, UP)]).last());
    }

    #[test]
    fn end_immediately_after_a_wheel_sees_the_scrolled_frame() {
        let mixed = transcript(&[(Duration::ZERO, &format!("{UP}\x1b[F"))]);
        assert_eq!(mixed.len(), 3);
        assert_eq!(mixed[1], transcript(&[(IDLE, UP)])[1]);
        assert_eq!(mixed[2], mixed[0]);
    }

    #[test]
    fn end_after_an_immediate_burst_flushes_only_one_scroll_frame() {
        let (app, _home) = transcript_app();
        let bytes = format!("{}\x1b[F", UP.repeat(12));
        let mixed = scripted_frames(app, SIZE, Duration::ZERO, &[(Duration::ZERO, &bytes)]);
        assert_eq!(mixed.len(), 3);
        assert_eq!(mixed[1], transcript(&[(IDLE, UP); 12])[12]);
        assert_eq!(mixed[2], mixed[0]);
    }

    #[test]
    fn an_immediate_dialog_burst_shares_one_frame_before_enter() {
        let bytes = format!("{}\r", DOWN.repeat(3));
        let mixed = tasks(0, &[(Duration::ZERO, &bytes)]);
        assert_eq!(mixed.len(), 3);
        assert_eq!(mixed[1], tasks(0, &[(IDLE, DOWN); 3])[3]);
        assert!(mixed[2].join("\n").contains("output-03"));
    }

    #[test]
    fn end_after_an_early_history_request_follows_the_bottom() {
        let mixed = transcript(&[
            (Duration::ZERO, "\x1b[H"),
            (FRAME_INTERVAL, &format!("{UP}\x1b[F")),
        ]);
        assert_eq!(mixed.len(), 4);
        assert!(mixed[2].join("\n").contains("ask 100"));
        assert!(mixed[3].join("\n").contains("ask 299"));
    }

    fn click_scrolled_thought(update: bool) {
        struct AfterWheel(std::cell::Cell<usize>);

        impl SessionPort for AfterWheel {
            fn send(&self, _: Command) {}
            fn drain(&self) -> Vec<Update> {
                let round = self.0.get();
                self.0.set(round + 1);
                if round == 1 {
                    vec![Update::DaemonCapabilities {
                        can_drain: true,
                        environments_supported: true,
                    }]
                } else {
                    Vec::new()
                }
            }
            fn shutdown(self: Box<Self>) {}
        }

        let run = |bytes: &str| {
            let (mut app, _home) = status_app("local", "fixture-model", None);
            app.fullscreen = true;
            app.thinking_detail = Detail::Collapsed;
            let mut rows = window_rows(20);
            let mut thought = (*row_with(
                "thought",
                "Summary.\nRevealed detail.",
                RowKind::Thinking,
                None,
            ))
            .clone();
            thought.display = Some("Summary.".into());
            rows.insert(16, Arc::new(thought));
            app.apply(Update::Snapshot(Box::new(ViewSnapshot {
                session_id: "s1".into(),
                rows,
                focus: "main".into(),
                history_complete: true,
                ..ViewSnapshot::default()
            })));
            if update {
                app.host = Box::new(AfterWheel(Default::default()));
            }
            frames(app, &[(Duration::ZERO, bytes)])
        };
        let scrolled = run(UP);
        let row = scrolled[1]
            .iter()
            .position(|line| line.contains("Summary."))
            .unwrap();
        assert!(!scrolled[0][row].contains("Summary."));
        let y = row + 1;
        let clicked = run(&format!("{UP}\x1b[<0;5;{y}M\x1b[<0;5;{y}m"));
        assert_eq!(clicked.len(), 3);
        assert_eq!(clicked[1], scrolled[1]);
        assert!(clicked[2].join("\n").contains("Revealed detail."));
    }

    #[test]
    fn an_immediate_click_expands_the_thought_in_the_scrolled_frame() {
        click_scrolled_thought(false);
    }

    #[test]
    fn a_host_update_before_the_click_keeps_the_scroll_pending() {
        click_scrolled_thought(true);
    }

    #[test]
    fn continuous_input_yields_at_the_frame_deadline() {
        let frames = transcript(&[(Duration::ZERO, &UP.repeat(12))]);
        assert_eq!(frames.len(), 4);
        for pair in frames.windows(2) {
            assert_eq!(pair[0][..8], pair[1][4..12]);
        }
    }

    fn numbered(prefix: &str, count: usize, separator: &str) -> String {
        (1..=count)
            .map(|n| format!("{prefix}-{n}"))
            .collect::<Vec<_>>()
            .join(separator)
    }

    fn markdown_frames(body: &str, input: &[(Duration, &str)]) -> Vec<Vec<String>> {
        let (mut app, _home) = status_app("local", "fixture-model", None);
        app.fullscreen = true;
        app.apply(Update::Snapshot(Box::new(ViewSnapshot {
            session_id: "s1".into(),
            rows: vec![
                row_with(
                    "start",
                    &numbered("intro", 15, "\n\n"),
                    RowKind::AssistantMessage,
                    None,
                ),
                row_with("u1", "alpha", RowKind::UserMessage, None),
                row_with("a1", body, RowKind::AssistantMessage, None),
                row_with("u2", "beta", RowKind::UserMessage, None),
                row_with(
                    "a2",
                    &numbered("B", 8, "\n\n"),
                    RowKind::AssistantMessage,
                    None,
                ),
            ],
            focus: "main".into(),
            history_complete: true,
            ..ViewSnapshot::default()
        })));
        app.frame((80, 16));
        let block = app
            .history
            .iter()
            .position(|b| matches!(b, Block::Assistant(text) if text == body))
            .unwrap();
        assert_ne!(app.estimate(block, 80), app.rows(block, 80).len());
        scripted_frames(app, (80, 16), Duration::ZERO, input)
    }

    #[test]
    fn scrolling_from_the_bottom_into_a_fence_preserves_each_row() {
        let code = format!("~~~\n{}\n~~~", numbered("A", 60, "\n"));
        let separate = markdown_frames(&code, &[(IDLE, UP); 16]);
        assert_eq!(separate.len(), 17);
        assert!(separate[0][0].contains("B-4"), "{:?}", separate[0]);
        for (count, label) in [
            (9, "[Copy]"),
            (10, "A-60"),
            (11, "A-59"),
            (12, "A-58"),
            (16, "A-54"),
        ] {
            let together = markdown_frames(&code, &[(IDLE, &UP.repeat(count))]);
            assert_eq!(together.len(), 2);
            assert!(separate[count][0].contains(label), "{}", separate[count][0]);
            assert_eq!(together[1], separate[count], "{count} wheel reports");
        }
        let split = markdown_frames(&code, &[(IDLE, UP), (IDLE, &UP.repeat(15))]);
        assert_eq!(split.len(), 3);
        assert_eq!(split.last(), separate.last());
    }

    fn check_markdown_scroll(body: &str) {
        let home = (IDLE, "\x1b[H");
        let mut steps = vec![home];
        steps.extend([(IDLE, DOWN); 120]);
        let down = markdown_frames(body, &steps);
        let distance = down.len() - 2;
        assert!((30..120).contains(&distance));
        assert_eq!(down.last(), down.first());
        for count in [distance - 5, distance] {
            let together = markdown_frames(body, &[home, (IDLE, &DOWN.repeat(count))]);
            assert_eq!(together.len(), 3);
            assert_eq!(together[2], down[count + 1], "{count} wheel reports");
        }

        let up = markdown_frames(body, &[(IDLE, UP); 18]);
        assert_eq!(up.len(), 19);
        assert_eq!(
            markdown_frames(body, &[(IDLE, &UP.repeat(18))]).last(),
            up.last()
        );
    }

    #[test]
    fn wheel_bursts_cross_unmeasured_code_in_both_directions() {
        check_markdown_scroll(&format!("~~~\n{}\n~~~", numbered("code", 24, "\n")));
    }

    #[test]
    fn wheel_bursts_cross_wrapped_words_in_both_directions() {
        check_markdown_scroll(&numbered("long-paragraph-word", 60, " "));
    }

    #[test]
    fn wheel_bursts_cross_unmeasured_tables_in_both_directions() {
        let rows = (1..=20)
            .map(|n| format!("| item | {n} |"))
            .collect::<Vec<_>>()
            .join("\n");
        check_markdown_scroll(&format!("| name | value |\n| --- | --- |\n{rows}"));
    }
}
