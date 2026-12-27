use super::*;

#[test]
pub(super) fn interrupted_branch_retry_opens_a_draft_at_the_original_cut() {
    for fullscreen in [false, true] {
        let (mut app, sent, _home) = isolated_line_app(fullscreen);
        let mut snapshot = line_title_snapshot(true, false);
        let mut history = crate::projection::Projection::default();
        for event in [
            serde_json::json!({
                "id":"create", "sequence": 6, "create_at": 1000, "type":"branch", "name":"create",
                "data": {"branch":"b-titled", "at":{"kind":"sequence", "sequence":4},
                    "title":"Parser regression", "prompt":"Original task",
                    "source":{"kind":"user", "operation_id":"op"}}
            }),
            serde_json::json!({
                "id":"failed", "sequence": 7, "create_at": 2000, "type":"branch", "name":"create-failed",
                "data":{"branch":"b-titled", "status":"cancelled", "createEvent":6,
                    "reason":dim_agent_types::BRANCH_CREATE_SESSION_CLOSED}
            }),
        ] {
            history.replay("main", &serde_json::from_value(event).unwrap());
        }
        snapshot.lines[1] = history.line_views()[0].clone();
        app.apply(Update::Snapshot(Box::new(snapshot)));
        let press = |app: &mut App, code| {
            app.handle(InputEvent::Key(crate::ui::terminal::KeyEvent::new(
                code,
                Modifiers::NONE,
            )));
        };
        for cancel in [true, false] {
            for c in "/lines".chars() {
                press(&mut app, KeyCode::Char(c));
            }
            press(&mut app, KeyCode::Enter);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Enter);
            assert_eq!(app.line_title.text(), "Parser regression");
            assert!(sent.borrow().is_empty());
            if cancel {
                press(&mut app, KeyCode::Esc);
                assert!(app.line_draft.is_none());
            } else {
                for c in "retry task".chars() {
                    press(&mut app, KeyCode::Char(c));
                }
                press(&mut app, KeyCode::Enter);
            }
        }
        assert!(
            matches!(sent.borrow().as_slice(), [Command::OpenLine { parent, at: 4, prompt, title, .. }] if parent == "main" && prompt == "retry task" && title.as_deref() == Some("Parser regression"))
        );
    }
}

#[test]
pub(super) fn branch_title_entry_supports_slash_branch_and_b_in_scrollback_and_fullscreen() {
    use crate::ui::render::panel::{strip_escapes, visible_width};

    let key = |code, mods| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, mods));
    let plain = |code| key(code, Modifiers::NONE);
    let type_text = |app: &mut App, text: &str| {
        for c in text.chars() {
            app.handle(plain(KeyCode::Char(c)));
        }
    };
    let screen = |app: &mut App, size: (u16, u16)| {
        let frame = app.frame(size);
        assert!(
            frame
                .live
                .iter()
                .all(|row| visible_width(row) <= size.0 as usize),
            "every live row fits {size:?}"
        );
        frame
            .live
            .iter()
            .map(|row| strip_escapes(row))
            .collect::<Vec<_>>()
            .join("\n")
    };

    for fullscreen in [false, true] {
        let (mut app, sent, home) = isolated_line_app(fullscreen);
        assert_ne!(app.home, std::path::Path::new("/tmp"));
        let make_snapshot = |offers_title: bool| line_title_snapshot(offers_title, false);

        app.apply(Update::Snapshot(Box::new(make_snapshot(true))));
        assert_eq!(
            line_name(&app.snapshot.as_ref().unwrap().lines, "b-titled"),
            "Parser regression"
        );
        let mut side_snap = make_snapshot(true);
        side_snap.side = Some(SideLine {
            id: "b-titled".into(),
            title: Some("Parser regression".into()),
            purpose: "Compare the two parser versions.".into(),
            state: LineState::Working,
            rows: Vec::new(),
        });
        app.apply(Update::Snapshot(Box::new(side_snap)));
        let side_shown = screen(&mut app, (100, 32));
        assert!(
            side_shown.contains("⑂ Parser regression · b-titled"),
            "side panel prefers title: {side_shown}"
        );
        app.apply(Update::Snapshot(Box::new(make_snapshot(true))));

        app.draft_line(None, 4, "Compare the two parser versions.");
        let shown = screen(&mut app, (100, 32));
        assert!(
            shown.contains("new line from main · after message 1"),
            "{shown}"
        );
        assert!(shown.contains("Title (optional)"), "{shown}");
        assert!(shown.contains("Task"), "{shown}");
        assert!(
            shown.contains("Tab switch field · Enter open · Esc cancel"),
            "{shown}"
        );
        assert!(
            !app.line_title_focused(),
            "default focus stays on task body"
        );
        let narrow = screen(&mut app, (28, 20));
        assert!(
            narrow.contains("Title"),
            "narrow layout stays readable: {narrow}"
        );

        app.handle(key(KeyCode::Enter, Modifiers::SHIFT));
        type_text(&mut app, "Report the first differing token.");
        app.handle(plain(KeyCode::Tab));
        assert!(app.line_title_focused(), "Tab switches focus to title");

        app.handle(InputEvent::Paste("First line\nSecond line".into()));
        assert!(
            app.notice
                .as_ref()
                .is_some_and(|(msg, _)| msg == t("Line title must be a single line")),
            "multiline paste prompts immediately"
        );
        let with_break = screen(&mut app, (100, 32));
        assert!(
            with_break.contains("First line↵Second line"),
            "line break renders safely on a single row: {with_break}"
        );
        let before = sent.borrow().len();
        app.handle(plain(KeyCode::Enter));
        assert_eq!(
            sent.borrow().len(),
            before,
            "multiline title is refused before creation"
        );
        assert_eq!(
            app.composer.text(),
            "Compare the two parser versions.\nReport the first differing token.",
            "task draft is preserved after multiline title refusal"
        );

        app.line_title.clear();
        app.line_title.toggle();
        type_text(
            &mut app,
            &"x".repeat(dim_agent_types::BRANCH_TITLE_LIMIT + 1),
        );
        app.handle(plain(KeyCode::Enter));
        assert_eq!(
            sent.borrow().len(),
            before,
            "over-limit title is refused before creation"
        );
        assert!(
            app.notice
                .as_ref()
                .is_some_and(|(msg, _)| msg.contains("120")),
            "over-limit notice names the character limit"
        );

        app.line_title.clear();
        app.line_title.toggle();
        type_text(&mut app, "Parser regression");
        app.handle(key(KeyCode::Enter, Modifiers::SHIFT));
        assert!(
            app.notice
                .as_ref()
                .is_some_and(|(msg, _)| msg == t("Line title must be a single line"))
        );
        app.handle(plain(KeyCode::Enter));
        match sent.borrow().last() {
            Some(Command::OpenLine {
                parent,
                at,
                prompt,
                title,
                ..
            }) => {
                assert_eq!(parent, "main");
                assert_eq!(*at, 4);
                assert_eq!(
                    prompt,
                    "Compare the two parser versions.\nReport the first differing token."
                );
                assert_eq!(title.as_deref(), Some("Parser regression"));
            }
            other => panic!(
                "fullscreen={fullscreen}: expected OpenLine, got {:?}",
                other.is_some()
            ),
        }
        assert!(app.line_draft.is_none() && app.line_title.is_empty());

        app.draft_line(None, 4, "cancel me");
        app.handle(plain(KeyCode::Tab));
        type_text(&mut app, "Abandoned title");
        let count = sent.borrow().len();
        app.handle(plain(KeyCode::Esc));
        assert_eq!(sent.borrow().len(), count, "Esc cancels without opening");
        assert!(app.line_draft.is_none() && app.line_title.is_empty() && app.composer.is_empty());

        type_text(&mut app, "/branch Verify the existing fixtures");
        let slash_view = screen(&mut app, (100, 32));
        assert!(slash_view.contains("Title (optional)"), "{slash_view}");
        app.handle(plain(KeyCode::Tab));
        type_text(&mut app, "   ");
        app.handle(plain(KeyCode::Tab));
        assert!(!app.line_title_focused(), "Tab switches back to task");
        app.handle(plain(KeyCode::Enter));
        match sent.borrow().last() {
            Some(Command::OpenLine { prompt, title, .. }) => {
                assert_eq!(prompt, "Verify the existing fixtures");
                assert_eq!(*title, None, "whitespace-only title is omitted");
            }
            _ => panic!("expected untitled OpenLine from /branch"),
        }

        type_text(&mut app, "/branch ");
        app.handle(plain(KeyCode::Tab));
        type_text(&mut app, "From slash");
        let count = sent.borrow().len();
        app.handle(plain(KeyCode::Enter));
        assert_eq!(sent.borrow().len(), count, "empty task does not open");
        assert!(
            !app.line_title_focused(),
            "focus returns to task to complete /branch"
        );
        assert_eq!(
            app.line_title.text(),
            "From slash",
            "title draft survives empty task rejection"
        );
        type_text(&mut app, "Run the suite");
        app.handle(plain(KeyCode::Enter));
        match sent.borrow().last() {
            Some(Command::OpenLine { prompt, title, .. }) => {
                assert_eq!(prompt, "Run the suite");
                assert_eq!(title.as_deref(), Some("From slash"));
            }
            _ => panic!("expected titled OpenLine from /branch"),
        }

        type_text(&mut app, "/branch ");
        app.handle(plain(KeyCode::Tab));
        assert!(app.line_title_focused());
        app.apply(Update::Snapshot(Box::new(make_snapshot(false))));
        assert!(
            !app.line_title_visible() && !app.line_title_focused(),
            "losing server feature hides title input and drops title focus"
        );
        let hidden = screen(&mut app, (100, 32));
        assert!(
            !hidden.contains("Title (optional)"),
            "title input is hidden when feature is absent: {hidden}"
        );
        type_text(&mut app, "Legacy task");
        app.handle(plain(KeyCode::Enter));
        match sent.borrow().last() {
            Some(Command::OpenLine { prompt, title, .. }) => {
                assert_eq!(prompt, "Legacy task");
                assert_eq!(*title, None);
            }
            _ => panic!("expected untitled OpenLine without feature"),
        }
        history::flush();
        assert!(
            home.0.path().join("input-history.json").exists(),
            "history writes stay inside the test-owned home"
        );
    }
}

#[test]
pub(super) fn line_title_keeps_shift_tab_for_permissions_while_tab_switches_fields() {
    let key = |code, mods| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, mods));
    let plain = |code| key(code, Modifiers::NONE);
    let type_text = |app: &mut App, text: &str| {
        for c in text.chars() {
            app.handle(plain(KeyCode::Char(c)));
        }
    };

    for fullscreen in [false, true] {
        for via_b in [false, true] {
            let (mut app, sent, _home) = isolated_line_app(fullscreen);
            app.apply(Update::Snapshot(Box::new(line_title_snapshot(true, false))));
            if via_b {
                app.draft_line(None, 4, "Compare versions");
            } else {
                type_text(&mut app, "/branch Compare versions");
            }
            assert!(app.line_title_visible() && !app.line_title_focused());

            for backtab in [
                key(KeyCode::BackTab, Modifiers::SHIFT),
                key(KeyCode::BackTab, Modifiers::NONE),
            ] {
                let before = sent.borrow().len();
                app.handle(backtab);
                assert!(
                    !app.line_title_focused(),
                    "fullscreen={fullscreen} via_b={via_b}: Shift+Tab keeps focus in task"
                );
                assert_eq!(sent.borrow().len(), before + 1);
                assert!(
                    matches!(
                        sent.borrow().last(),
                        Some(Command::SetPermission {
                            change: crate::args::permission::PresetSelection::Next,
                            ..
                        })
                    ),
                    "fullscreen={fullscreen} via_b={via_b}: Shift+Tab cycles permissions"
                );
            }

            let before = sent.borrow().len();
            app.handle(plain(KeyCode::Tab));
            assert!(
                app.line_title_focused(),
                "fullscreen={fullscreen} via_b={via_b}: Tab switches to title"
            );
            assert_eq!(
                sent.borrow().len(),
                before,
                "Tab does not emit SetPermission"
            );
            app.handle(plain(KeyCode::Tab));
            assert!(
                !app.line_title_focused(),
                "fullscreen={fullscreen} via_b={via_b}: Tab switches back to task"
            );
        }
    }
}

#[test]
pub(super) fn line_draft_title_enter_never_runs_shell_while_normal_shell_still_works() {
    let key = |code, mods| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, mods));
    let plain = |code| key(code, Modifiers::NONE);
    let type_text = |app: &mut App, text: &str| {
        for c in text.chars() {
            app.handle(plain(KeyCode::Char(c)));
        }
    };

    for fullscreen in [false, true] {
        let (mut app, sent, _home) = isolated_line_app(fullscreen);
        app.apply(Update::Snapshot(Box::new(line_title_snapshot(true, false))));
        app.draft_line(None, 4, "initial");
        for _ in 0.."initial".len() {
            app.handle(plain(KeyCode::Backspace));
        }
        assert!(app.composer.is_empty());

        type_text(&mut app, "!echo ok");
        app.handle(plain(KeyCode::Tab));
        assert!(app.line_title_focused());
        type_text(&mut app, "Shell check");
        app.handle(plain(KeyCode::Enter));

        assert!(
            !sent
                .borrow()
                .iter()
                .any(|command| matches!(command, Command::ShellRun { .. })),
            "fullscreen={fullscreen}: line title Enter must never execute ShellRun"
        );
        assert!(
            matches!(
                sent.borrow().last(),
                Some(Command::OpenLine {
                    parent,
                    at: 4,
                    prompt,
                    title,
                    ..
                }) if parent == "main"
                    && prompt == "!echo ok"
                    && title.as_deref() == Some("Shell check")
            ),
            "fullscreen={fullscreen}: line title Enter opens the line with literal prompt"
        );

        type_text(&mut app, "!echo ok");
        app.handle(plain(KeyCode::Enter));
        assert!(
            matches!(
                sent.borrow().last(),
                Some(Command::ShellRun {
                    command,
                    private: false,
                    ..
                }) if command == "echo ok"
            ),
            "fullscreen={fullscreen}: ordinary composer shell entry still runs ShellRun"
        );
    }
}

#[test]
pub(super) fn line_title_validation_preserves_draft_on_ctrl_s_and_unmatched_mention_submit() {
    let key = |code, mods| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, mods));
    let plain = |code| key(code, Modifiers::NONE);
    let type_text = |app: &mut App, text: &str| {
        for c in text.chars() {
            app.handle(plain(KeyCode::Char(c)));
        }
    };

    for fullscreen in [false, true] {
        let (mut app, sent, _home) = isolated_line_app(fullscreen);
        app.apply(Update::Snapshot(Box::new(line_title_snapshot(true, true))));
        app.draft_line(None, 4, "Keep this task body");
        app.handle(plain(KeyCode::Tab));
        app.handle(InputEvent::Paste("Bad\nTitle".into()));
        app.handle(plain(KeyCode::Tab));
        assert!(!app.line_title_focused());

        let before = sent.borrow().len();
        app.handle(key(KeyCode::Char('s'), Modifiers::CTRL));
        assert_eq!(
            sent.borrow().len(),
            before,
            "fullscreen={fullscreen}: Ctrl+S refuses invalid title before creating"
        );
        assert_eq!(
            app.composer.text(),
            "Keep this task body",
            "fullscreen={fullscreen}: Ctrl+S refusal preserves task draft"
        );
        assert_eq!(app.line_title.text(), "Bad\nTitle");
        assert_eq!(
            app.line_draft.as_ref().map(|d| (d.parent.as_str(), d.at)),
            Some(("main", 4))
        );

        app.line_title.clear();
        app.line_title.toggle();
        type_text(&mut app, "Fixed title");
        app.handle(plain(KeyCode::Enter));
        assert_eq!(sent.borrow().len(), before + 1);
        assert!(matches!(
            sent.borrow().last(),
            Some(Command::OpenLine {
                parent,
                at: 4,
                prompt,
                title,
                ..
            }) if parent == "main"
                && prompt == "Keep this task body"
                && title.as_deref() == Some("Fixed title")
        ));

        app.apply(Update::Snapshot(Box::new(line_title_snapshot(true, false))));
        app.draft_line(None, 4, "Check ");
        app.handle(plain(KeyCode::Tab));
        app.handle(InputEvent::Paste("Multi\nLine".into()));
        app.handle(plain(KeyCode::Tab));
        type_text(&mut app, "@missing");
        assert!(app.composer.mention_open());

        let before = sent.borrow().len();
        app.handle(plain(KeyCode::Enter));
        assert_eq!(
            sent.borrow().len(),
            before,
            "fullscreen={fullscreen}: unmatched @query Enter refuses invalid title"
        );
        assert_eq!(
            app.composer.text(),
            "Check @missing",
            "fullscreen={fullscreen}: unmatched @query refusal preserves task draft"
        );
        assert_eq!(app.line_title.text(), "Multi\nLine");
        assert_eq!(
            app.line_draft.as_ref().map(|d| (d.parent.as_str(), d.at)),
            Some(("main", 4))
        );

        app.handle(plain(KeyCode::Esc));
        app.line_title.clear();
        app.line_title.toggle();
        type_text(&mut app, "Clean title");
        app.handle(plain(KeyCode::Enter));
        assert_eq!(sent.borrow().len(), before + 1);
        assert!(matches!(
            sent.borrow().last(),
            Some(Command::OpenLine {
                parent,
                at: 4,
                prompt,
                title,
                ..
            }) if parent == "main"
                && prompt == "Check @missing"
                && title.as_deref() == Some("Clean title")
        ));
    }
}

#[test]
pub(super) fn line_title_accepts_paste_ignores_ctrl_v_and_keeps_composer_clipboard_in_task() {
    use crate::media::clipboard::terminal::{Reply, Status};

    let key = |code, mods| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, mods));
    let plain = |code| key(code, Modifiers::NONE);
    let type_text = |app: &mut App, text: &str| {
        for c in text.chars() {
            app.handle(plain(KeyCode::Char(c)));
        }
    };
    let deliver_terminal = |app: &mut App, id: &str, text: &str| {
        let reply = |status| {
            InputEvent::Clipboard(Reply {
                id: Some(id.to_owned()),
                status,
            })
        };
        app.handle(reply(Status::Data {
            mime: ".".into(),
            data: b"text/plain".to_vec(),
        }));
        app.handle(reply(Status::Done));
        app.handle(reply(Status::Data {
            mime: "text/plain".into(),
            data: text.as_bytes().to_vec(),
        }));
        app.handle(reply(Status::Done));
    };

    let (mut app, _sent, _home) = isolated_line_app(false);
    app.apply(Update::Snapshot(Box::new(line_title_snapshot(true, false))));

    type_text(&mut app, "/branch Keep prompt");
    app.handle(plain(KeyCode::Tab));
    assert!(app.line_title_focused());
    app.handle(InputEvent::Paste("Bracketed title".into()));
    assert_eq!(app.line_title.text(), "Bracketed title");
    assert_eq!(app.composer.text(), "/branch Keep prompt");
    assert!(app.notice.is_none());

    app.handle(InputEvent::Paste("\nSecond line".into()));
    assert_eq!(app.line_title.text(), "Bracketed title\nSecond line");
    assert_eq!(app.composer.text(), "/branch Keep prompt");
    assert_eq!(
        app.notice.as_ref().map(|(msg, _)| msg.as_str()),
        Some(t("Line title must be a single line"))
    );

    for terminal_clipboard in [true, false] {
        app.terminal_clipboard = terminal_clipboard;
        app.notice = None;
        app.terminal_requests.clear();
        let before_reads = app.clipboard_reads;
        let before_title = app.line_title.text().to_owned();
        app.handle(key(KeyCode::Char('v'), Modifiers::CTRL));
        assert!(
            app.clipboard.is_none(),
            "terminal_clipboard={terminal_clipboard}: Ctrl+V in title must not start clipboard read"
        );
        assert!(
            app.terminal_requests.is_empty(),
            "terminal_clipboard={terminal_clipboard}: Ctrl+V in title must not emit terminal request"
        );
        assert_eq!(app.clipboard_reads, before_reads);
        assert_eq!(app.line_title.text(), before_title);
        assert_eq!(app.composer.text(), "/branch Keep prompt");
        assert!(app.notice.is_none());
    }
    app.handle(plain(KeyCode::Esc));

    app.terminal_clipboard = true;
    app.draft_line(None, 4, "Prompt ");
    assert!(!app.line_title_focused());
    app.handle(key(KeyCode::Char('v'), Modifiers::CTRL));
    let task_read = format!("dim-{}", app.clipboard_reads);
    app.handle(plain(KeyCode::Tab));
    assert!(app.line_title_focused());
    deliver_terminal(&mut app, &task_read, "body tail");
    assert!(
        app.line_title.is_empty(),
        "terminal clipboard reply started in task must not write into title after Tab"
    );
    assert_eq!(
        app.composer.text(),
        "Prompt body tail",
        "terminal clipboard reply started in task lands in task body after Tab"
    );
    app.handle(plain(KeyCode::Esc));

    app.terminal_clipboard = false;
    app.draft_line(None, 4, "Native ");
    let (send, receive) = std::sync::mpsc::channel();
    app.clipboard = Some(ClipboardRead::Native(receive));
    app.handle(plain(KeyCode::Tab));
    assert!(app.line_title_focused());
    send.send(Ok(crate::media::clipboard::Source::Text("body".into())))
        .unwrap();
    app.tick();
    assert!(
        app.line_title.is_empty(),
        "native clipboard reply started in task must not write into title after Tab"
    );
    assert_eq!(
        app.composer.text(),
        "Native body",
        "native clipboard reply started in task lands in task body after Tab"
    );
}

#[test]
pub(super) fn command_palette_stashes_and_restores_line_title_without_leaking_to_temp_commands() {
    let key = |code, mods| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, mods));
    let plain = |code| key(code, Modifiers::NONE);
    let type_text = |app: &mut App, text: &str| {
        for c in text.chars() {
            app.handle(plain(KeyCode::Char(c)));
        }
    };

    let (mut app, sent, _home) = isolated_line_app(false);
    app.apply(Update::Snapshot(Box::new(line_title_snapshot(true, false))));

    type_text(&mut app, "/branch task");
    app.handle(plain(KeyCode::Tab));
    type_text(&mut app, "Title A");
    app.handle(plain(KeyCode::Tab));
    app.handle(key(KeyCode::Char('p'), Modifiers::CTRL));
    app.handle(plain(KeyCode::Esc));
    assert_eq!(app.composer.text(), "/branch task");
    assert_eq!(app.line_title.text(), "Title A");
    app.handle(plain(KeyCode::Enter));
    assert!(matches!(
        sent.borrow().last(),
        Some(Command::OpenLine { prompt, title, .. })
            if prompt == "task" && title.as_deref() == Some("Title A")
    ));

    type_text(&mut app, "/branch stashed task");
    app.handle(plain(KeyCode::Tab));
    type_text(&mut app, "Title A");
    app.handle(plain(KeyCode::Tab));
    app.handle(key(KeyCode::Char('p'), Modifiers::CTRL));
    type_text(&mut app, "branch");
    app.handle(plain(KeyCode::Tab));
    type_text(&mut app, "temp");
    assert!(
        app.line_title.is_empty(),
        "temporary /branch command must not borrow stashed title"
    );
    app.handle(plain(KeyCode::Enter));
    assert!(matches!(
        sent.borrow().last(),
        Some(Command::OpenLine { prompt, title, .. })
            if prompt == "temp" && title.is_none()
    ));
    assert_eq!(app.composer.text(), "/branch stashed task");
    assert_eq!(app.line_title.text(), "Title A");
    app.handle(plain(KeyCode::Enter));
    assert!(matches!(
        sent.borrow().last(),
        Some(Command::OpenLine { prompt, title, .. })
            if prompt == "stashed task" && title.as_deref() == Some("Title A")
    ));

    app.draft_line(None, 4, "from cut");
    app.handle(plain(KeyCode::Tab));
    type_text(&mut app, "Title B");
    app.handle(plain(KeyCode::Tab));
    app.handle(key(KeyCode::Char('p'), Modifiers::CTRL));
    type_text(&mut app, "branch");
    app.handle(plain(KeyCode::Tab));
    type_text(&mut app, "temp from b");
    app.handle(plain(KeyCode::Enter));
    assert!(matches!(
        sent.borrow().last(),
        Some(Command::OpenLine { at: 9, prompt, title, .. })
            if prompt == "temp from b" && title.is_none()
    ));
    assert_eq!(app.composer.text(), "from cut");
    assert_eq!(app.line_title.text(), "Title B");
    assert_eq!(app.line_draft.as_ref().map(|d| d.at), Some(4));
    app.handle(plain(KeyCode::Enter));
    assert!(matches!(
        sent.borrow().last(),
        Some(Command::OpenLine { at: 4, prompt, title, .. })
            if prompt == "from cut" && title.as_deref() == Some("Title B")
    ));
}

#[test]
pub(super) fn line_draft_from_palette_isolates_stashed_shell_branch_and_text_drafts() {
    let key = |code, mods| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, mods));
    let plain = |code| key(code, Modifiers::NONE);
    let type_text = |app: &mut App, text: &str| {
        for c in text.chars() {
            app.handle(plain(KeyCode::Char(c)));
        }
    };
    let open_timeline_b = |app: &mut App| {
        app.handle(key(KeyCode::Char('p'), Modifiers::CTRL));
        type_text(app, "timeline");
        app.handle(plain(KeyCode::Enter));
        assert!(matches!(app.prompt, Some(Prompt::Timeline(_))));
        app.handle(plain(KeyCode::Char('b')));
        assert!(app.line_draft.is_some());
    };
    let clear_task = |app: &mut App| {
        app.handle(plain(KeyCode::End));
        let count = app.composer.text().chars().count();
        for _ in 0..count {
            app.handle(plain(KeyCode::Backspace));
        }
    };

    for fullscreen in [false, true] {
        let (mut app, sent, _home) = isolated_line_app(fullscreen);
        app.apply(Update::Snapshot(Box::new(line_title_snapshot(true, false))));
        app.composer.push_history("!echo from-history");

        type_text(&mut app, "!echo saved");
        assert_eq!(app.composer.shell(), Some(Shell::Recorded));
        open_timeline_b(&mut app);
        clear_task(&mut app);
        assert!(
            app.composer.is_empty() && app.composer.shell().is_none(),
            "fullscreen={fullscreen}: clearing temporary b task must not restore stashed shell"
        );
        assert!(app.line_draft.is_some() && app.palette_stash.is_some());

        app.handle(plain(KeyCode::Tab));
        type_text(&mut app, "Check");
        let before = sent.borrow().len();
        app.handle(plain(KeyCode::Enter));
        assert_eq!(sent.borrow().len(), before);
        assert!(!app.line_title_focused() && app.line_draft.is_some());

        app.handle(plain(KeyCode::Up));
        assert_eq!(app.composer.shell(), None);
        assert_eq!(app.composer.text(), "!echo from-history");
        clear_task(&mut app);
        type_text(&mut app, "!echo ok");
        app.handle(plain(KeyCode::Tab));
        app.handle(plain(KeyCode::Enter));
        assert!(matches!(
            sent.borrow().last(),
            Some(Command::OpenLine {
                at: 4,
                prompt,
                title,
                ..
            }) if prompt == "!echo ok" && title.as_deref() == Some("Check")
        ));
        assert_eq!(app.composer.shell(), Some(Shell::Recorded));
        assert_eq!(app.composer.text(), "echo saved");
        assert!(app.line_draft.is_none() && app.line_title.is_empty());
        app.handle(plain(KeyCode::Enter));
        assert!(matches!(
            sent.borrow().last(),
            Some(Command::ShellRun {
                command,
                private: false,
                ..
            }) if command == "echo saved"
        ));

        for saved_title in [None, Some("Saved title")] {
            type_text(&mut app, "/branch saved");
            if let Some(title) = saved_title {
                app.handle(plain(KeyCode::Tab));
                type_text(&mut app, title);
                app.handle(plain(KeyCode::Tab));
            }
            open_timeline_b(&mut app);
            app.handle(plain(KeyCode::Tab));
            type_text(&mut app, "Temporary");
            app.handle(plain(KeyCode::Tab));
            clear_task(&mut app);
            assert!(
                app.composer.is_empty(),
                "fullscreen={fullscreen}: clearing b task must not pull stashed /branch draft"
            );
            assert_eq!(app.line_draft.as_ref().map(|d| d.at), Some(4));
            assert_eq!(app.line_title.text(), "Temporary");

            let before = sent.borrow().len();
            app.handle(plain(KeyCode::Tab));
            app.handle(plain(KeyCode::Enter));
            assert_eq!(
                sent.borrow().len(),
                before,
                "empty temporary b draft must not submit stashed /branch"
            );
            type_text(&mut app, "Replacement task");
            app.handle(plain(KeyCode::Tab));
            app.handle(plain(KeyCode::Enter));
            assert!(matches!(
                sent.borrow().last(),
                Some(Command::OpenLine {
                    at: 4,
                    prompt,
                    title,
                    ..
                }) if prompt == "Replacement task" && title.as_deref() == Some("Temporary")
            ));
            assert_eq!(app.composer.text(), "/branch saved");
            assert_eq!(app.line_title.text(), saved_title.unwrap_or(""));
            app.handle(plain(KeyCode::Enter));
            assert!(matches!(
                sent.borrow().last(),
                Some(Command::OpenLine {
                    at: 9,
                    prompt,
                    title,
                    ..
                }) if prompt == "saved" && title.as_deref() == saved_title
            ));
        }

        type_text(&mut app, "private-draft");
        open_timeline_b(&mut app);
        app.handle(plain(KeyCode::Tab));
        type_text(&mut app, "Temporary");
        app.handle(plain(KeyCode::Tab));
        clear_task(&mut app);
        assert!(
            app.composer.is_empty(),
            "fullscreen={fullscreen}: clearing b task must not pull stashed plain text"
        );
        assert_eq!(app.line_title.text(), "Temporary");
        app.handle(plain(KeyCode::Esc));
        assert!(app.line_draft.is_none() && app.line_title.is_empty());
        assert_eq!(app.composer.text(), "private-draft");
        clear_task(&mut app);

        type_text(&mut app, "/branch saved-untitled");
        app.handle(key(KeyCode::Char('p'), Modifiers::CTRL));
        type_text(&mut app, "branch");
        app.handle(plain(KeyCode::Tab));
        type_text(&mut app, "temp");
        app.handle(plain(KeyCode::Tab));
        type_text(&mut app, "Temp title");
        let saved = app.save_device_draft().expect("stashed draft saved");
        let (mut resumed, _, _resumed_home) = isolated_line_app(fullscreen);
        resumed.apply(Update::Snapshot(Box::new(line_title_snapshot(true, false))));
        resumed.restore_device_draft(saved);
        assert_eq!(resumed.composer.text(), "/branch saved-untitled");
        assert!(
            resumed.line_title.is_empty(),
            "device draft restore must not mix temporary title onto stashed untitled /branch"
        );

        resumed.composer.clear();
        resumed.draft_line(None, 4, "cut task");
        resumed.handle(plain(KeyCode::Tab));
        type_text(&mut resumed, "Cut title");
        resumed.handle(plain(KeyCode::Tab));
        let saved = resumed.save_device_draft().expect("active b draft saved");
        let (mut target, _, _target_home) = isolated_line_app(fullscreen);
        target.apply(Update::Snapshot(Box::new(line_title_snapshot(true, false))));
        target.restore_device_draft(saved);
        assert_eq!(target.composer.text(), "cut task");
        assert_eq!(target.line_title.text(), "Cut title");
        assert_eq!(target.line_draft.as_ref().map(|d| d.at), Some(4));
    }
}

#[test]
pub(super) fn line_title_validation_preserves_attachments_and_defers_to_remote_mention_search() {
    let key = |code, mods| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, mods));
    let plain = |code| key(code, Modifiers::NONE);
    let type_text = |app: &mut App, text: &str| {
        for c in text.chars() {
            app.handle(plain(KeyCode::Char(c)));
        }
    };

    let (mut app, sent, home) = isolated_line_app(false);
    let work = home.0.path().join("work");
    let docs = work.join("docs");
    std::fs::create_dir(&docs).unwrap();
    std::fs::write(docs.join("readme.md"), "hello").unwrap();
    app.apply(Update::Snapshot(Box::new(line_title_snapshot(true, true))));

    app.draft_line(None, 4, "Review ");
    app.handle(InputEvent::Paste("line1\nline2\nline3\nline4".into()));
    let expected_body = app.composer.expanded_text();
    assert!(expected_body.contains("line1\nline2\nline3\nline4"));
    app.handle(plain(KeyCode::Tab));
    app.handle(InputEvent::Paste("Bad\nTitle".into()));
    app.handle(plain(KeyCode::Tab));

    let before = sent.borrow().len();
    app.handle(key(KeyCode::Char('s'), Modifiers::CTRL));
    assert_eq!(sent.borrow().len(), before);
    assert_eq!(app.composer.expanded_text(), expected_body);
    assert_eq!(app.line_title.text(), "Bad\nTitle");
    assert_eq!(app.line_draft.as_ref().map(|d| d.at), Some(4));

    app.handle(plain(KeyCode::Enter));
    assert_eq!(sent.borrow().len(), before);
    assert_eq!(app.composer.expanded_text(), expected_body);
    assert_eq!(app.line_title.text(), "Bad\nTitle");

    app.line_title.clear();
    app.line_title.toggle();
    type_text(&mut app, "Fixed draft title");
    app.handle(plain(KeyCode::Enter));
    assert_eq!(sent.borrow().len(), before + 1);
    assert!(matches!(
        sent.borrow().last(),
        Some(Command::OpenLine {
            at: 4,
            prompt,
            title,
            ..
        }) if prompt == &expected_body && title.as_deref() == Some("Fixed draft title")
    ));

    app.apply(Update::Snapshot(Box::new(line_title_snapshot(true, false))));
    app.composer.set_root(docs);
    app.draft_line(None, 4, "See ");
    app.handle(plain(KeyCode::Tab));
    app.handle(InputEvent::Paste("Bad\nTitle".into()));
    app.handle(plain(KeyCode::Tab));
    type_text(&mut app, "@read");
    assert!(app.composer.mention_open());
    let theme = test_theme();
    let deadline = Instant::now() + Duration::from_secs(5);
    while {
        let _ = app.composer.mention_panel(80, &theme.palette);
        app.composer.mention_searching() && Instant::now() < deadline
    } {
        std::thread::yield_now();
    }
    app.notice = None;
    let before = sent.borrow().len();
    app.handle(plain(KeyCode::Enter));
    assert_eq!(sent.borrow().len(), before);
    assert!(
        app.composer.text().contains("@readme.md"),
        "matching @ completion accepts candidate instead of submitting: {}",
        app.composer.text()
    );
    assert!(
        app.notice.is_none(),
        "matching @ completion must not trigger title validation notice"
    );
    assert_eq!(app.line_title.text(), "Bad\nTitle");
    app.handle(plain(KeyCode::Esc));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let socket_dir = home.0.path().join("r");
        std::fs::create_dir(&socket_dir).unwrap();
        std::fs::set_permissions(&socket_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let endpoint = socket_dir.join("d.sock");
        let target = runtime.block_on(async {
            let listener = tokio::net::UnixListener::bind(&endpoint).unwrap();
            std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
            let server = tokio::spawn(async move {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let (read, mut write) = stream.into_split();
                let mut lines = BufReader::new(read).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let req: serde_json::Value = serde_json::from_str(&line).unwrap();
                    if req["method"] == "hello" {
                        let reply = serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": req["id"],
                            "result": {
                                "instanceId": "remote-1",
                                "serverVersion": "test",
                                "protocolVersion": 4,
                                "features": [
                                    "session.create",
                                    "session.history",
                                    "session.history.latestTurn",
                                    "session.input.pending.blockPresence",
                                    "session.branch_create.title"
                                ],
                                "daemonProfile": {"kind": "product"}
                            }
                        });
                        write
                            .write_all(format!("{reply}\n").as_bytes())
                            .await
                            .unwrap();
                    }
                }
            });
            let mut options = crate::args::Options::parse(
                ["--home".into(), home.0.path().to_str().unwrap().to_owned()].into_iter(),
            )
            .unwrap();
            options.select_workspace(work.to_string_lossy().into_owned(), Some(endpoint));
            let link = crate::client::connect_inner(&options, true, crate::locale::Locale::En)
                .await
                .unwrap()
                .unwrap();
            let devices = Devices::new(options);
            let target = devices.initial(&link.client);
            server.abort();
            target
        });
        app.composer
            .set_remote(target, work.to_string_lossy().into_owned());
        app.draft_line(None, 4, "Inspect ");
        app.handle(plain(KeyCode::Tab));
        app.handle(InputEvent::Paste("Bad\nTitle".into()));
        app.handle(plain(KeyCode::Tab));
        type_text(&mut app, "@remote");
        let theme = test_theme();
        let _ = app.composer.mention_panel(80, &theme.palette);
        assert!(app.composer.mention_searching());
        app.notice = None;
        let before = sent.borrow().len();
        app.handle(plain(KeyCode::Enter));
        assert_eq!(sent.borrow().len(), before);
        assert!(
            app.notice.is_none(),
            "Enter during active remote mention search must not trigger title validation"
        );
        assert_eq!(app.composer.text(), "Inspect @remote");
        assert_eq!(app.line_title.text(), "Bad\nTitle");
    }
}

#[test]
pub(super) fn send_now_stop_submits_origin_draft_without_consuming_temp_branch() {
    let key = |code, mods| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, mods));
    let plain = |code| key(code, Modifiers::NONE);
    let type_text = |app: &mut App, text: &str| {
        for c in text.chars() {
            app.handle(plain(KeyCode::Char(c)));
        }
    };
    let describe_commands = |commands: &[Command]| -> Vec<String> {
        commands
            .iter()
            .map(|command| match command {
                Command::Submit { text, mode, .. } => format!("submit({mode:?}, {text:?})"),
                Command::OpenLine {
                    parent,
                    at,
                    prompt,
                    title,
                    ..
                } => format!(
                    "open_line(parent={parent:?}, at={at}, prompt={prompt:?}, title={title:?})"
                ),
                _ => "other".to_owned(),
            })
            .collect()
    };
    let running_with_queue = |queued: &[(&str, &str)]| {
        let mut snapshot = line_title_snapshot(true, true);
        snapshot.queued = queued
            .iter()
            .map(|(id, text)| crate::model::view::QueuedInput {
                id: (*id).into(),
                text: (*text).into(),
                display: None,
                held: true,
                recallable: true,
            })
            .collect();
        snapshot
    };

    for fullscreen in [false, true] {
        let (mut app, sent, _home) = isolated_line_app(fullscreen);
        app.apply(Update::Snapshot(Box::new(running_with_queue(&[]))));

        type_text(&mut app, "original");
        app.handle(key(KeyCode::Enter, Modifiers::CTRL));
        assert!(app.send_now.is_some());

        app.handle(key(KeyCode::Char('p'), Modifiers::CTRL));
        type_text(&mut app, "branch");
        app.handle(plain(KeyCode::Tab));
        type_text(&mut app, "temporary");
        app.handle(plain(KeyCode::Tab));
        type_text(&mut app, "New title");
        assert!(app.line_title_focused());

        let before_stop = sent.borrow().len();
        app.apply(Update::Stopped { error: None });
        {
            let after = sent.borrow();
            let emitted = &after[before_stop..];
            assert_eq!(
                emitted.len(),
                1,
                "fullscreen={fullscreen}: stop must emit exactly one command for the origin draft: {}",
                describe_commands(emitted).join(", ")
            );
            assert!(
                matches!(
                    &emitted[0],
                    Command::Submit {
                        text,
                        mode: SubmitMode::Queue,
                        ..
                    } if text == "original"
                ),
                "fullscreen={fullscreen}: stop must submit original draft, not temporary /branch: {}",
                describe_commands(emitted).join(", ")
            );
        }
        assert_eq!(app.composer.text(), "/branch temporary");
        assert_eq!(app.line_title.text(), "New title");
        assert!(app.line_title_focused());

        let before_branch = sent.borrow().len();
        app.handle(plain(KeyCode::Enter));
        {
            let after = sent.borrow();
            let emitted = &after[before_branch..];
            assert_eq!(emitted.len(), 1);
            assert!(matches!(
                &emitted[0],
                Command::OpenLine {
                    parent,
                    at: 9,
                    prompt,
                    title,
                    ..
                } if parent == "main"
                    && prompt == "temporary"
                    && title.as_deref() == Some("New title")
            ));
        }

        app.apply(Update::Snapshot(Box::new(running_with_queue(&[(
            "q1", "queued",
        )]))));
        type_text(&mut app, "origin queued");
        app.handle(key(KeyCode::Enter, Modifiers::CTRL));
        app.handle(key(KeyCode::Char('p'), Modifiers::CTRL));
        type_text(&mut app, "branch");
        app.handle(plain(KeyCode::Tab));
        type_text(&mut app, "queued temp");
        app.handle(plain(KeyCode::Tab));
        type_text(&mut app, "Queued title");
        app.apply(Update::Withdrawn(dim_agent_types::UserInput {
            content: vec![dim_agent_types::ContentBlock::Text {
                text: "queued".into(),
            }],
        }));
        assert_eq!(app.composer.text(), "/branch queued temp");
        assert_eq!(app.line_title.text(), "Queued title");
        let before_queued_stop = sent.borrow().len();
        app.apply(Update::Stopped { error: None });
        {
            let after = sent.borrow();
            let emitted = &after[before_queued_stop..];
            assert_eq!(emitted.len(), 1);
            assert!(
                matches!(
                    &emitted[0],
                    Command::Submit {
                        text,
                        mode: SubmitMode::Queue,
                        ..
                    } if text == "queued\norigin queued"
                ),
                "fullscreen={fullscreen}: stop must submit recalled + original draft, not temporary /branch: {}",
                describe_commands(emitted).join(", ")
            );
        }
        assert_eq!(app.composer.text(), "/branch queued temp");
        assert_eq!(app.line_title.text(), "Queued title");
        app.handle(plain(KeyCode::Esc));

        app.apply(Update::Snapshot(Box::new(running_with_queue(&[(
            "q2",
            "recalled b",
        )]))));
        type_text(&mut app, "origin b");
        app.handle(key(KeyCode::Enter, Modifiers::CTRL));
        app.draft_line(None, 4, "cut task");
        app.handle(plain(KeyCode::Tab));
        type_text(&mut app, "Cut title");
        let before_title_enter = sent.borrow().len();
        app.handle(plain(KeyCode::Enter));
        assert_eq!(
            sent.borrow().len(),
            before_title_enter,
            "fullscreen={fullscreen}: title Enter must be refused while send-now is stopping"
        );
        assert!(
            app.notice
                .as_ref()
                .is_some_and(|(msg, _)| msg.contains("still stopping the run")),
            "fullscreen={fullscreen}: refused title Enter explains why: {:?}",
            app.notice
        );
        assert_eq!(app.composer.text(), "cut task");
        assert_eq!(app.line_title.text(), "Cut title");
        app.apply(Update::Withdrawn(dim_agent_types::UserInput {
            content: vec![dim_agent_types::ContentBlock::Text {
                text: "recalled b".into(),
            }],
        }));
        let before_b_stop = sent.borrow().len();
        app.apply(Update::Stopped { error: None });
        {
            let after = sent.borrow();
            let emitted = &after[before_b_stop..];
            assert_eq!(emitted.len(), 1);
            assert!(
                matches!(
                    &emitted[0],
                    Command::Submit {
                        text,
                        mode: SubmitMode::Queue,
                        ..
                    } if text == "recalled b\norigin b"
                ),
                "fullscreen={fullscreen}: stop must not open temporary b draft: {}",
                describe_commands(emitted).join(", ")
            );
        }
        assert_eq!(app.line_draft.as_ref().map(|d| d.at), Some(4));
        assert_eq!(app.composer.text(), "cut task");
        assert_eq!(app.line_title.text(), "Cut title");
        app.handle(plain(KeyCode::Enter));
        assert!(matches!(
            sent.borrow().last(),
            Some(Command::OpenLine {
                at: 4,
                prompt,
                title,
                ..
            }) if prompt == "cut task" && title.as_deref() == Some("Cut title")
        ));

        app.apply(Update::Snapshot(Box::new(running_with_queue(&[]))));
        type_text(&mut app, "keep on stop error");
        app.handle(key(KeyCode::Enter, Modifiers::CTRL));
        app.handle(key(KeyCode::Char('p'), Modifiers::CTRL));
        type_text(&mut app, "branch");
        app.handle(plain(KeyCode::Tab));
        type_text(&mut app, "temp err");
        let before_err_stop = sent.borrow().len();
        app.apply(Update::Stopped {
            error: Some("stop failed".into()),
        });
        assert_eq!(sent.borrow().len(), before_err_stop);
        assert_eq!(app.composer.text(), "/branch temp err");
        app.handle(plain(KeyCode::Esc));
        assert_eq!(
            app.composer.text(),
            "keep on stop error",
            "fullscreen={fullscreen}: cancelling temp /branch after failed stop restores origin draft"
        );
        app.composer.clear();

        app.apply(Update::Snapshot(Box::new(running_with_queue(&[(
            "q3",
            "queued only",
        )]))));
        app.handle(key(KeyCode::Enter, Modifiers::CTRL));
        type_text(&mut app, "/branch");
        app.handle(plain(KeyCode::Tab));
        type_text(&mut app, "after slash");
        app.handle(plain(KeyCode::Tab));
        type_text(&mut app, "Empty origin");
        app.apply(Update::Withdrawn(dim_agent_types::UserInput {
            content: vec![dim_agent_types::ContentBlock::Text {
                text: "queued only".into(),
            }],
        }));
        let before_empty_stop = sent.borrow().len();
        app.apply(Update::Stopped { error: None });
        {
            let after = sent.borrow();
            let emitted = &after[before_empty_stop..];
            assert_eq!(emitted.len(), 1);
            assert!(matches!(
                &emitted[0],
                Command::Submit {
                    text,
                    mode: SubmitMode::Queue,
                    ..
                } if text == "queued only"
            ));
        }
        assert_eq!(app.composer.text(), "/branch after slash");
        assert_eq!(app.line_title.text(), "Empty origin");
    }
}

#[test]
pub(super) fn send_now_stop_does_not_bypass_multiline_line_title_validation() {
    let key = |code, mods| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, mods));
    let plain = |code| key(code, Modifiers::NONE);
    let type_text = |app: &mut App, text: &str| {
        for c in text.chars() {
            app.handle(plain(KeyCode::Char(c)));
        }
    };

    let describe_commands = |commands: &[Command]| -> Vec<String> {
        commands
            .iter()
            .map(|command| match command {
                Command::Submit { text, mode, .. } => format!("submit({mode:?}, {text:?})"),
                Command::OpenLine {
                    parent,
                    at,
                    prompt,
                    title,
                    ..
                } => format!(
                    "open_line(parent={parent:?}, at={at}, prompt={prompt:?}, title={title:?})"
                ),
                _ => "other".to_owned(),
            })
            .collect()
    };

    for fullscreen in [false, true] {
        let (mut app, sent, _home) = isolated_line_app(fullscreen);
        app.apply(Update::Snapshot(Box::new(line_title_snapshot(true, true))));

        type_text(&mut app, "original");
        app.handle(key(KeyCode::Enter, Modifiers::CTRL));
        app.handle(key(KeyCode::Char('p'), Modifiers::CTRL));
        type_text(&mut app, "branch");
        app.handle(plain(KeyCode::Tab));
        type_text(&mut app, "temporary");
        app.handle(plain(KeyCode::Tab));
        app.handle(InputEvent::Paste("Wrong\nTitle".into()));
        assert_eq!(app.line_title.text(), "Wrong\nTitle");

        let before_stop = sent.borrow().len();
        app.apply(Update::Stopped { error: None });
        {
            let after = sent.borrow();
            let emitted = &after[before_stop..];
            assert_eq!(
                emitted.len(),
                1,
                "fullscreen={fullscreen}: stop must submit only the origin draft: {}",
                describe_commands(emitted).join(", ")
            );
            assert!(
                matches!(
                    &emitted[0],
                    Command::Submit {
                        text,
                        mode: SubmitMode::Queue,
                        ..
                    } if text == "original"
                ),
                "fullscreen={fullscreen}: stop must not bypass title validation or open /branch: {}",
                describe_commands(emitted).join(", ")
            );
        }
        assert_eq!(app.composer.text(), "/branch temporary");
        assert_eq!(app.line_title.text(), "Wrong\nTitle");

        let before_invalid_enter = sent.borrow().len();
        app.handle(plain(KeyCode::Enter));
        assert_eq!(sent.borrow().len(), before_invalid_enter);
        assert_eq!(
            app.notice.as_ref().map(|(msg, _)| msg.as_str()),
            Some(t("Line title must be a single line"))
        );
        assert_eq!(app.composer.text(), "/branch temporary");
        assert_eq!(app.line_title.text(), "Wrong\nTitle");

        app.handle(plain(KeyCode::Tab));
        app.notice = None;
        app.handle(plain(KeyCode::Enter));
        assert_eq!(sent.borrow().len(), before_invalid_enter);
        assert_eq!(
            app.notice.as_ref().map(|(msg, _)| msg.as_str()),
            Some(t("Line title must be a single line"))
        );
        assert_eq!(app.composer.text(), "/branch temporary");
        assert_eq!(app.line_title.text(), "Wrong\nTitle");

        app.line_title.clear();
        app.line_title.toggle();
        type_text(&mut app, "Fixed title");
        app.handle(plain(KeyCode::Enter));
        {
            let after = sent.borrow();
            let emitted = &after[before_invalid_enter..];
            assert_eq!(emitted.len(), 1);
            assert!(matches!(
                &emitted[0],
                Command::OpenLine {
                    parent,
                    at: 9,
                    prompt,
                    title,
                    ..
                } if parent == "main"
                    && prompt == "temporary"
                    && title.as_deref() == Some("Fixed title")
            ));
        }
    }
}

#[test]
pub(super) fn send_now_snapshot_stays_bound_across_history_and_stashed_drafts() {
    let key = |code, mods| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, mods));
    let plain = |code| key(code, Modifiers::NONE);
    let type_text = |app: &mut App, text: &str| {
        for c in text.chars() {
            app.handle(plain(KeyCode::Char(c)));
        }
    };
    let open_temp_branch_with_invalid_title = |app: &mut App| {
        app.handle(key(KeyCode::Char('p'), Modifiers::CTRL));
        type_text(app, "branch");
        app.handle(plain(KeyCode::Tab));
        type_text(app, "temporary");
        app.handle(plain(KeyCode::Tab));
        app.handle(InputEvent::Paste("Wrong\nTitle".into()));
        assert_eq!(app.composer.text(), "/branch temporary");
        assert_eq!(app.line_title.text(), "Wrong\nTitle");
        assert!(app.line_title_focused());
    };
    let setup = |fullscreen: bool| {
        let (mut app, sent, home) = isolated_line_app(fullscreen);
        app.apply(Update::Snapshot(Box::new(line_title_snapshot(true, true))));
        app.composer.push_history("baseline");
        app.composer.push_history("run");
        (app, sent, home)
    };
    let assert_only_submit = |sent: &[Command], expected: &str, label: &str| {
        assert_eq!(
            sent.len(),
            1,
            "{label}: expected exactly one command, got {}",
            describe(sent).join(", ")
        );
        assert!(
            matches!(
                &sent[0],
                Command::Submit {
                    text,
                    mode: SubmitMode::Queue,
                    ..
                } if text == expected
            ),
            "{label}: expected Submit({expected:?}), got {}",
            describe(sent).join(", ")
        );
    };

    for fullscreen in [false, true] {
        {
            let (mut app, sent, _home) = setup(fullscreen);
            type_text(&mut app, "original");
            app.handle(key(KeyCode::Enter, Modifiers::CTRL));
            app.handle(plain(KeyCode::Home));
            app.handle(plain(KeyCode::Up));
            app.handle(plain(KeyCode::Up));
            assert_eq!(app.composer.text(), "baseline");
            open_temp_branch_with_invalid_title(&mut app);

            let before = sent.borrow().len();
            app.apply(Update::Stopped { error: None });
            assert_only_submit(
                &sent.borrow()[before..],
                "original",
                &format!("late fullscreen={fullscreen}"),
            );
            assert_eq!(app.composer.text(), "/branch temporary");
            assert_eq!(app.line_title.text(), "Wrong\nTitle");

            app.handle(plain(KeyCode::Esc));
            assert_eq!(app.composer.text(), "baseline");
            app.handle(plain(KeyCode::Down));
            assert_eq!(app.composer.text(), "run");
            app.handle(plain(KeyCode::Down));
            assert_eq!(app.composer.text(), "original");
            app.handle(plain(KeyCode::Down));
            assert!(
                app.composer.is_empty(),
                "late fullscreen={fullscreen}: exiting history must not resurrect sent draft"
            );
        }

        {
            let (mut app, sent, _home) = setup(fullscreen);
            type_text(&mut app, "original");
            app.handle(key(KeyCode::Enter, Modifiers::CTRL));
            open_temp_branch_with_invalid_title(&mut app);
            app.handle(plain(KeyCode::Esc));
            assert_eq!(app.composer.text(), "original");
            app.handle(plain(KeyCode::Home));
            app.handle(plain(KeyCode::Up));
            app.handle(plain(KeyCode::Up));
            assert_eq!(app.composer.text(), "baseline");

            let before = sent.borrow().len();
            app.apply(Update::Stopped { error: None });
            assert_only_submit(
                &sent.borrow()[before..],
                "original",
                &format!("history fullscreen={fullscreen}"),
            );
            assert_eq!(app.composer.text(), "baseline");
            app.handle(plain(KeyCode::Down));
            assert_eq!(app.composer.text(), "run");
            app.handle(plain(KeyCode::Down));
            assert_eq!(app.composer.text(), "original");
            app.handle(plain(KeyCode::Down));
            assert!(
                app.composer.is_empty(),
                "history fullscreen={fullscreen}: exiting history must not resurrect sent draft"
            );
        }

        {
            let (mut app, sent, _home) = setup(fullscreen);
            type_text(&mut app, "private-draft");
            app.handle(key(KeyCode::Char('p'), Modifiers::CTRL));
            type_text(&mut app, "branch");
            app.handle(plain(KeyCode::Tab));
            type_text(&mut app, "original");
            assert_eq!(app.composer.text(), "/branch original");
            app.handle(plain(KeyCode::Home));
            for _ in 0..8 {
                app.handle(plain(KeyCode::Delete));
            }
            assert_eq!(app.composer.text(), "original");
            app.handle(key(KeyCode::Enter, Modifiers::CTRL));
            app.handle(plain(KeyCode::End));
            for _ in 0..8 {
                app.handle(plain(KeyCode::Backspace));
            }
            assert_eq!(app.composer.text(), "private-draft");

            let before = sent.borrow().len();
            app.apply(Update::Stopped { error: None });
            assert_only_submit(
                &sent.borrow()[before..],
                "original",
                &format!("other fullscreen={fullscreen}"),
            );
            assert_eq!(app.composer.text(), "private-draft");
        }

        {
            let (mut app, sent, _home) = setup(fullscreen);
            type_text(&mut app, "original");
            app.handle(key(KeyCode::Enter, Modifiers::CTRL));
            open_temp_branch_with_invalid_title(&mut app);

            let before = sent.borrow().len();
            app.apply(Update::Stopped { error: None });
            assert_only_submit(
                &sent.borrow()[before..],
                "original",
                &format!("invalid fullscreen={fullscreen}"),
            );
            assert_eq!(app.composer.text(), "/branch temporary");
            assert_eq!(app.line_title.text(), "Wrong\nTitle");

            let before_enter = sent.borrow().len();
            app.handle(plain(KeyCode::Enter));
            assert_eq!(sent.borrow().len(), before_enter);
            assert_eq!(
                app.notice.as_ref().map(|(msg, _)| msg.as_str()),
                Some(t("Line title must be a single line"))
            );
            assert_eq!(app.composer.text(), "/branch temporary");
            assert_eq!(app.line_title.text(), "Wrong\nTitle");
        }

        {
            let (mut app, sent, _home) = setup(fullscreen);
            type_text(&mut app, "original");
            app.handle(key(KeyCode::Enter, Modifiers::CTRL));
            open_temp_branch_with_invalid_title(&mut app);
            app.handle(plain(KeyCode::Esc));
            assert_eq!(app.composer.text(), "original");

            let before = sent.borrow().len();
            app.apply(Update::Stopped { error: None });
            assert_only_submit(
                &sent.borrow()[before..],
                "original",
                &format!("back fullscreen={fullscreen}"),
            );
            assert!(app.composer.is_empty());
        }

        {
            let (mut app, sent, _home) = setup(fullscreen);
            type_text(&mut app, "original");
            app.handle(key(KeyCode::Enter, Modifiers::CTRL));
            open_temp_branch_with_invalid_title(&mut app);
            app.handle(plain(KeyCode::Tab));
            assert!(!app.line_title_focused());
            app.handle(plain(KeyCode::Esc));
            assert_eq!(app.composer.text(), "original");

            let before = sent.borrow().len();
            app.apply(Update::Stopped { error: None });
            assert_only_submit(
                &sent.borrow()[before..],
                "original",
                &format!("body fullscreen={fullscreen}"),
            );
            assert!(app.composer.is_empty());
        }

        {
            let (mut app, sent, home) = setup(fullscreen);
            app.composer.set_accepts_images(true);
            type_text(&mut app, "with img");
            let path = home.0.path().join("snap.png");
            wide_png(&path, 32);
            let image =
                crate::ui::composer::read_planned(&app.composer.plan_files(&[path]).unwrap())
                    .unwrap()
                    .remove(0)
                    .unwrap();
            app.composer.attach_image(image).unwrap();
            app.handle(key(KeyCode::Enter, Modifiers::CTRL));
            open_temp_branch_with_invalid_title(&mut app);
            app.handle(plain(KeyCode::Esc));
            assert_eq!(app.composer.text(), "with img [Image]");
            app.handle(plain(KeyCode::Home));
            app.handle(plain(KeyCode::Up));
            assert_eq!(app.composer.text(), "run");

            let before = sent.borrow().len();
            app.apply(Update::Stopped { error: None });
            let after = sent.borrow();
            let emitted = &after[before..];
            assert!(
                matches!(
                    emitted,
                    [Command::SubmitDraft {
                        parts,
                        mode: SubmitMode::Queue,
                        ..
                    }] if matches!(
                        parts.as_slice(),
                        [
                            DraftPart::Text(text),
                            DraftPart::Block(dim_agent_types::ContentBlock::Image { .. })
                        ] if text == "with img "
                    )
                ),
                "image snapshot clone fullscreen={fullscreen}: {}",
                describe(emitted).join(", ")
            );
            assert_eq!(app.composer.text(), "run");
        }
    }
}

#[test]
pub(super) fn send_now_detached_handles_cancel_reject_device_and_session_switch() {
    let key = |code, mods| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, mods));
    let plain = |code| key(code, Modifiers::NONE);
    let type_text = |app: &mut App, text: &str| {
        for c in text.chars() {
            app.handle(plain(KeyCode::Char(c)));
        }
    };
    let setup = |fullscreen: bool| {
        let (mut app, sent, home) = isolated_line_app(fullscreen);
        app.apply(Update::Snapshot(Box::new(line_title_snapshot(true, true))));
        app.composer.push_history("baseline");
        app.composer.push_history("run");
        (app, sent, home)
    };

    for fullscreen in [false, true] {
        {
            let (mut app, sent, _home) = setup(fullscreen);
            type_text(&mut app, "original");
            app.handle(key(KeyCode::Enter, Modifiers::CTRL));
            app.handle(plain(KeyCode::Home));
            app.handle(plain(KeyCode::Up));
            app.handle(plain(KeyCode::Up));
            assert_eq!(app.composer.text(), "baseline");

            app.handle(plain(KeyCode::Esc));
            assert!(
                app.notice
                    .as_ref()
                    .is_some_and(|(msg, _)| msg.contains("Send now cancelled")),
                "cancel detached fullscreen={fullscreen}: {:?}",
                app.notice
            );
            app.apply(Update::Withdrawn(dim_agent_types::UserInput {
                content: vec![dim_agent_types::ContentBlock::Text {
                    text: "recalled".into(),
                }],
            }));
            assert_eq!(
                app.composer.text(),
                "baseline",
                "cancel detached fullscreen={fullscreen}: withdrawn must not overwrite browsed draft"
            );
            let before = sent.borrow().len();
            app.apply(Update::Stopped { error: None });
            assert_eq!(sent.borrow().len(), before);
            assert_eq!(app.composer.text(), "baseline");

            app.handle(plain(KeyCode::Down));
            app.handle(plain(KeyCode::Down));
            assert_eq!(
                app.composer.text(),
                "recalled\noriginal",
                "cancel detached fullscreen={fullscreen}: clearing active draft restores cancelled snapshot"
            );
        }

        {
            let (mut app, sent, _home) = setup(fullscreen);
            type_text(&mut app, "first");
            app.handle(key(KeyCode::Enter, Modifiers::CTRL));
            app.handle(plain(KeyCode::Esc));
            for _ in 0..5 {
                app.handle(plain(KeyCode::Backspace));
            }
            type_text(&mut app, "revised");
            app.handle(key(KeyCode::Enter, Modifiers::CTRL));
            app.handle(plain(KeyCode::Home));
            app.handle(plain(KeyCode::Up));
            assert_eq!(app.composer.text(), "run");

            let before = sent.borrow().len();
            app.apply(Update::Stopped { error: None });
            let after = sent.borrow();
            assert!(
                matches!(
                    &after[before..],
                    [Command::Submit {
                        text,
                        mode: SubmitMode::Queue,
                        ..
                    }] if text == "revised"
                ),
                "rearm detached fullscreen={fullscreen}: {}",
                describe(&after[before..]).join(", ")
            );
            assert_eq!(app.composer.text(), "run");
        }

        {
            let (mut app, sent, home) = setup(fullscreen);
            app.composer.set_accepts_images(true);
            type_text(&mut app, "img draft");
            let path = home.0.path().join("reject.png");
            wide_png(&path, 32);
            let image =
                crate::ui::composer::read_planned(&app.composer.plan_files(&[path]).unwrap())
                    .unwrap()
                    .remove(0)
                    .unwrap();
            app.composer.attach_image(image).unwrap();
            app.handle(key(KeyCode::Enter, Modifiers::CTRL));
            app.handle(key(KeyCode::Char('p'), Modifiers::CTRL));
            type_text(&mut app, "branch");
            app.handle(plain(KeyCode::Tab));
            type_text(&mut app, "temp");
            assert_eq!(app.composer.text(), "/branch temp");

            app.composer.set_accepts_images(false);
            let before = sent.borrow().len();
            app.apply(Update::Stopped { error: None });
            assert_eq!(sent.borrow().len(), before);
            assert!(
                app.notice
                    .as_ref()
                    .is_some_and(|(msg, _)| msg.contains("does not accept images")),
                "rejected detached fullscreen={fullscreen}: {:?}",
                app.notice
            );
            assert_eq!(app.composer.text(), "/branch temp");
            app.handle(plain(KeyCode::Esc));
            assert_eq!(
                app.composer.text(),
                "img draft [Image]",
                "rejected detached fullscreen={fullscreen}: cancelling temp /branch restores rejected snapshot"
            );
        }

        {
            let (mut app, sent, _home) = setup(fullscreen);
            type_text(&mut app, "original");
            app.handle(key(KeyCode::Enter, Modifiers::CTRL));
            app.handle(plain(KeyCode::Home));
            app.handle(plain(KeyCode::Up));
            app.handle(plain(KeyCode::Up));
            assert_eq!(app.composer.text(), "baseline");
            app.preparing_draft = Some(PreparingDraft {
                original: vec![DraftPart::Text("upload".into())],
                session: Origin::Session("s1".into()),
                line: "main".into(),
                cancel: tokio_util::sync::CancellationToken::new(),
            });

            let before = sent.borrow().len();
            app.apply(Update::Stopped { error: None });
            assert_eq!(sent.borrow().len(), before);
            assert!(
                app.notice.as_ref().is_some_and(|(msg, _)| {
                    msg.contains("The previous attachment submission is pending")
                }),
                "pending upload detached fullscreen={fullscreen}: {:?}",
                app.notice
            );
            assert_eq!(app.composer.text(), "baseline");
            app.handle(plain(KeyCode::Down));
            app.handle(plain(KeyCode::Down));
            assert_eq!(app.composer.text(), "original");
        }

        {
            let (mut app, _sent, _home) = setup(fullscreen);
            type_text(&mut app, "original");
            app.handle(key(KeyCode::Enter, Modifiers::CTRL));
            app.handle(plain(KeyCode::End));
            for _ in 0..8 {
                app.handle(plain(KeyCode::Backspace));
            }
            assert!(app.composer.is_empty());
            assert!(!app.switch_would_strand_drafts());
            let saved = app
                .save_device_draft()
                .expect("detached send-now draft must be saved for device switch");
            let (mut next, _next_sent, _next_home) = isolated_line_app(fullscreen);
            next.restore_device_draft(saved);
            assert_eq!(next.composer.text(), "original");
        }

        {
            let (mut app, _sent, _home) = setup(fullscreen);
            type_text(&mut app, "original");
            app.handle(key(KeyCode::Enter, Modifiers::CTRL));
            app.handle(plain(KeyCode::Home));
            app.handle(plain(KeyCode::Up));
            app.handle(plain(KeyCode::Up));
            assert_eq!(app.composer.text(), "baseline");
            app.handle(key(KeyCode::Char('p'), Modifiers::CTRL));
            app.composer.clear();
            app.run_command("timeline", "");
            assert!(matches!(app.prompt, Some(Prompt::Timeline(_))));
            assert!(app.composer.is_empty());
            assert!(
                app.switch_would_strand_drafts(),
                "device switch fullscreen={fullscreen}: palette_stash + detached send_now must block"
            );
        }

        {
            let (mut app, _sent, _home) = setup(fullscreen);
            type_text(&mut app, "original");
            app.handle(key(KeyCode::Enter, Modifiers::CTRL));
            app.handle(key(KeyCode::Char('p'), Modifiers::CTRL));
            type_text(&mut app, "branch");
            app.handle(plain(KeyCode::Tab));
            type_text(&mut app, "temp");
            assert!(
                app.switch_would_strand_drafts(),
                "device switch fullscreen={fullscreen}: active draft + detached send_now must block"
            );
        }

        {
            let (mut app, sent, _home) = setup(fullscreen);
            type_text(&mut app, "original");
            app.handle(key(KeyCode::Enter, Modifiers::CTRL));
            app.handle(plain(KeyCode::Home));
            app.handle(plain(KeyCode::Up));
            app.handle(plain(KeyCode::Up));
            app.switch_session("s2".into(), SwitchKind::Resumed);
            type_text(&mut app, "new session");
            app.apply(Update::Withdrawn(dim_agent_types::UserInput {
                content: vec![dim_agent_types::ContentBlock::Text {
                    text: "old queued".into(),
                }],
            }));
            assert_eq!(app.composer.text(), "new session");
            let before = sent.borrow().len();
            app.apply(Update::Stopped { error: None });
            assert_eq!(
                sent.borrow().len(),
                before,
                "session switch detached fullscreen={fullscreen}: stale stop must not submit"
            );
            assert_eq!(app.composer.text(), "new session");
        }

        {
            let (mut app, sent, _home) = setup(fullscreen);
            type_text(&mut app, "original");
            app.handle(key(KeyCode::Enter, Modifiers::CTRL));
            app.handle(key(KeyCode::Char('p'), Modifiers::CTRL));
            type_text(&mut app, "branch");
            app.handle(plain(KeyCode::Tab));
            type_text(&mut app, "temp");
            app.switch_session("s2".into(), SwitchKind::Resumed);
            type_text(&mut app, "new session");
            let before = sent.borrow().len();
            app.apply(Update::Stopped {
                error: Some("stop failed".into()),
            });
            assert_eq!(sent.borrow().len(), before);
            assert_eq!(app.composer.text(), "new session");
            assert!(
                app.notices.iter().any(|notice| {
                    notice.contains("Send now failed: stop failed")
                        && !notice.contains("the draft was kept")
                }),
                "session switch stop failure fullscreen={fullscreen}: {:?}",
                app.notices
            );
        }
    }
}

#[test]
pub(super) fn send_now_late_cancel_keeps_snapshot_when_composer_and_palette_stash_are_full() {
    let key = |code, mods| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, mods));
    let plain = |code| key(code, Modifiers::NONE);
    let type_text = |app: &mut App, text: &str| {
        for c in text.chars() {
            app.handle(plain(KeyCode::Char(c)));
        }
    };

    for fullscreen in [false, true] {
        let (mut app, sent, _home) = isolated_line_app(fullscreen);
        app.apply(Update::Snapshot(Box::new(line_title_snapshot(true, true))));
        app.composer.push_history("baseline");
        app.composer.push_history("run");

        type_text(&mut app, "original");
        app.handle(key(KeyCode::Enter, Modifiers::CTRL));
        app.handle(plain(KeyCode::Esc));
        assert!(
            app.notice
                .as_ref()
                .is_some_and(|(msg, _)| msg.contains("Send now cancelled")),
            "late cancel fullscreen={fullscreen}: {:?}",
            app.notice
        );
        app.handle(plain(KeyCode::Home));
        app.handle(plain(KeyCode::Up));
        app.handle(plain(KeyCode::Up));
        assert_eq!(app.composer.text(), "baseline");
        app.handle(key(KeyCode::Char('p'), Modifiers::CTRL));
        type_text(&mut app, "branch");
        app.handle(plain(KeyCode::Tab));
        type_text(&mut app, "temporary");
        app.handle(plain(KeyCode::Tab));
        app.handle(InputEvent::Paste("Wrong\nTitle".into()));
        assert_eq!(app.composer.text(), "/branch temporary");
        assert_eq!(app.line_title.text(), "Wrong\nTitle");

        app.apply(Update::Withdrawn(dim_agent_types::UserInput {
            content: vec![dim_agent_types::ContentBlock::Text {
                text: "recalled".into(),
            }],
        }));
        let before = sent.borrow().len();
        app.apply(Update::Stopped { error: None });
        assert_eq!(sent.borrow().len(), before);
        assert_eq!(app.composer.text(), "/branch temporary");
        assert_eq!(app.line_title.text(), "Wrong\nTitle");

        app.handle(plain(KeyCode::Esc));
        assert_eq!(app.composer.text(), "baseline");
        assert!(app.line_title.is_empty());
        app.handle(plain(KeyCode::Down));
        assert_eq!(app.composer.text(), "run");
        app.handle(plain(KeyCode::Down));
        assert_eq!(
            app.composer.text(),
            "recalled\noriginal",
            "late cancel fullscreen={fullscreen}: unsent snapshot must restore after history"
        );
    }
}

#[test]
pub(super) fn send_now_other_cancel_keeps_snapshot_alongside_palette_stash() {
    let key = |code, mods| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, mods));
    let plain = |code| key(code, Modifiers::NONE);
    let type_text = |app: &mut App, text: &str| {
        for c in text.chars() {
            app.handle(plain(KeyCode::Char(c)));
        }
    };

    for fullscreen in [false, true] {
        let (mut app, sent, _home) = isolated_line_app(fullscreen);
        app.apply(Update::Snapshot(Box::new(line_title_snapshot(true, true))));
        app.composer.push_history("baseline");
        app.composer.push_history("run");

        type_text(&mut app, "private-draft");
        app.handle(key(KeyCode::Char('p'), Modifiers::CTRL));
        type_text(&mut app, "branch");
        app.handle(plain(KeyCode::Tab));
        type_text(&mut app, "original");
        assert_eq!(app.composer.text(), "/branch original");
        app.handle(plain(KeyCode::Home));
        for _ in 0..8 {
            app.handle(plain(KeyCode::Delete));
        }
        assert_eq!(app.composer.text(), "original");

        app.handle(key(KeyCode::Enter, Modifiers::CTRL));
        app.handle(plain(KeyCode::Home));
        app.handle(plain(KeyCode::Up));
        app.handle(plain(KeyCode::Up));
        assert_eq!(app.composer.text(), "baseline");
        app.handle(plain(KeyCode::Esc));
        assert!(
            app.notice
                .as_ref()
                .is_some_and(|(msg, _)| msg.contains("Send now cancelled")),
            "other cancel fullscreen={fullscreen}: {:?}",
            app.notice
        );

        let before = sent.borrow().len();
        app.apply(Update::Stopped { error: None });
        assert_eq!(sent.borrow().len(), before);
        assert_eq!(app.composer.text(), "baseline");

        app.handle(plain(KeyCode::Down));
        assert_eq!(app.composer.text(), "run");
        app.handle(plain(KeyCode::Down));
        assert_eq!(app.composer.text(), "private-draft");
        app.handle(plain(KeyCode::End));
        app.handle(key(KeyCode::Char('u'), Modifiers::CTRL));
        assert_eq!(
            app.composer.text(),
            "original",
            "other cancel fullscreen={fullscreen}: clearing stashed draft must restore snapshot"
        );
    }
}

#[test]
pub(super) fn send_now_stop_failure_keeps_snapshot_when_composer_and_palette_stash_are_full() {
    let key = |code, mods| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, mods));
    let plain = |code| key(code, Modifiers::NONE);
    let type_text = |app: &mut App, text: &str| {
        for c in text.chars() {
            app.handle(plain(KeyCode::Char(c)));
        }
    };

    for fullscreen in [false, true] {
        let (mut app, sent, _home) = isolated_line_app(fullscreen);
        app.apply(Update::Snapshot(Box::new(line_title_snapshot(true, true))));
        app.composer.push_history("baseline");
        app.composer.push_history("run");

        type_text(&mut app, "original");
        app.handle(key(KeyCode::Enter, Modifiers::CTRL));
        app.handle(plain(KeyCode::Home));
        app.handle(plain(KeyCode::Up));
        app.handle(plain(KeyCode::Up));
        assert_eq!(app.composer.text(), "baseline");
        app.handle(key(KeyCode::Char('p'), Modifiers::CTRL));
        type_text(&mut app, "branch");
        app.handle(plain(KeyCode::Tab));
        type_text(&mut app, "temporary");
        app.handle(plain(KeyCode::Tab));
        app.handle(InputEvent::Paste("Wrong\nTitle".into()));

        app.apply(Update::Withdrawn(dim_agent_types::UserInput {
            content: vec![dim_agent_types::ContentBlock::Text {
                text: "recalled".into(),
            }],
        }));
        let before = sent.borrow().len();
        app.apply(Update::Stopped {
            error: Some("session_closed".into()),
        });
        assert_eq!(sent.borrow().len(), before);
        assert!(
            app.notices.iter().any(|notice| {
                notice.contains("Send now failed: session_closed; the draft was kept")
            }),
            "late fail fullscreen={fullscreen}: {:?}",
            app.notices
        );
        assert_eq!(app.composer.text(), "/branch temporary");
        assert_eq!(app.line_title.text(), "Wrong\nTitle");

        app.handle(plain(KeyCode::Esc));
        assert_eq!(app.composer.text(), "baseline");
        app.handle(plain(KeyCode::Down));
        assert_eq!(app.composer.text(), "run");
        app.handle(plain(KeyCode::Down));
        assert_eq!(
            app.composer.text(),
            "recalled\noriginal",
            "late fail fullscreen={fullscreen}: failed stop must preserve combined draft"
        );
    }
}

#[test]
pub(super) fn send_now_rejected_keeps_snapshot_when_composer_and_palette_stash_are_full() {
    let key = |code, mods| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, mods));
    let plain = |code| key(code, Modifiers::NONE);
    let type_text = |app: &mut App, text: &str| {
        for c in text.chars() {
            app.handle(plain(KeyCode::Char(c)));
        }
    };

    for fullscreen in [false, true] {
        let (mut app, sent, home) = isolated_line_app(fullscreen);
        app.apply(Update::Snapshot(Box::new(line_title_snapshot(true, true))));
        app.composer.push_history("baseline");
        app.composer.push_history("run");
        app.composer.set_accepts_images(true);
        type_text(&mut app, "img draft");
        let path = home.0.path().join("reject-full.png");
        wide_png(&path, 32);
        let image = crate::ui::composer::read_planned(&app.composer.plan_files(&[path]).unwrap())
            .unwrap()
            .remove(0)
            .unwrap();
        app.composer.attach_image(image).unwrap();

        app.handle(key(KeyCode::Enter, Modifiers::CTRL));
        app.handle(plain(KeyCode::Home));
        app.handle(plain(KeyCode::Up));
        app.handle(plain(KeyCode::Up));
        assert_eq!(app.composer.text(), "baseline");
        app.handle(key(KeyCode::Char('p'), Modifiers::CTRL));
        type_text(&mut app, "branch");
        app.handle(plain(KeyCode::Tab));
        type_text(&mut app, "temporary");
        app.handle(plain(KeyCode::Tab));
        app.handle(InputEvent::Paste("Wrong\nTitle".into()));

        app.composer.set_accepts_images(false);
        let before = sent.borrow().len();
        app.apply(Update::Stopped { error: None });
        assert_eq!(sent.borrow().len(), before);
        assert!(
            app.notice
                .as_ref()
                .is_some_and(|(msg, _)| msg.contains("does not accept images")),
            "rejected full fullscreen={fullscreen}: {:?}",
            app.notice
        );
        assert_eq!(app.composer.text(), "/branch temporary");
        assert_eq!(app.line_title.text(), "Wrong\nTitle");

        app.handle(plain(KeyCode::Esc));
        assert_eq!(app.composer.text(), "baseline");
        app.handle(plain(KeyCode::Down));
        assert_eq!(app.composer.text(), "run");
        app.handle(plain(KeyCode::Down));
        assert_eq!(
            app.composer.text(),
            "img draft [Image]",
            "rejected full fullscreen={fullscreen}: rejected snapshot must restore"
        );
    }
}

#[test]
pub(super) fn send_now_pending_attachment_keeps_snapshot_when_composer_and_palette_stash_are_full()
{
    let key = |code, mods| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, mods));
    let plain = |code| key(code, Modifiers::NONE);
    let type_text = |app: &mut App, text: &str| {
        for c in text.chars() {
            app.handle(plain(KeyCode::Char(c)));
        }
    };

    for fullscreen in [false, true] {
        let (mut app, sent, _home) = isolated_line_app(fullscreen);
        app.apply(Update::Snapshot(Box::new(line_title_snapshot(true, true))));
        app.composer.push_history("baseline");
        app.composer.push_history("run");

        type_text(&mut app, "original");
        app.handle(key(KeyCode::Enter, Modifiers::CTRL));
        app.handle(plain(KeyCode::Home));
        app.handle(plain(KeyCode::Up));
        app.handle(plain(KeyCode::Up));
        assert_eq!(app.composer.text(), "baseline");
        app.handle(key(KeyCode::Char('p'), Modifiers::CTRL));
        type_text(&mut app, "branch");
        app.handle(plain(KeyCode::Tab));
        type_text(&mut app, "temporary");
        app.handle(plain(KeyCode::Tab));
        app.handle(InputEvent::Paste("Wrong\nTitle".into()));

        app.preparing_draft = Some(PreparingDraft {
            original: vec![DraftPart::Text("upload".into())],
            session: Origin::Session("s1".into()),
            line: "main".into(),
            cancel: tokio_util::sync::CancellationToken::new(),
        });
        let before = sent.borrow().len();
        app.apply(Update::Stopped { error: None });
        assert_eq!(sent.borrow().len(), before);
        assert!(
            app.notice.as_ref().is_some_and(|(msg, _)| {
                msg.contains("The previous attachment submission is pending")
            }),
            "pending upload full fullscreen={fullscreen}: {:?}",
            app.notice
        );
        assert_eq!(app.composer.text(), "/branch temporary");
        assert_eq!(app.line_title.text(), "Wrong\nTitle");

        app.handle(plain(KeyCode::Esc));
        assert_eq!(app.composer.text(), "baseline");
        app.handle(plain(KeyCode::Down));
        assert_eq!(app.composer.text(), "run");
        app.handle(plain(KeyCode::Down));
        assert_eq!(
            app.composer.text(),
            "original",
            "pending upload full fullscreen={fullscreen}: retained snapshot must restore"
        );
    }
}

#[test]
pub(super) fn unsent_send_now_queue_preserves_device_switch_and_clears_on_session_switch() {
    let key = |code, mods| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, mods));
    let plain = |code| key(code, Modifiers::NONE);
    let type_text = |app: &mut App, text: &str| {
        for c in text.chars() {
            app.handle(plain(KeyCode::Char(c)));
        }
    };
    let setup = |fullscreen: bool| {
        let (mut app, sent, home) = isolated_line_app(fullscreen);
        app.apply(Update::Snapshot(Box::new(line_title_snapshot(true, true))));
        app.composer.push_history("baseline");
        app.composer.push_history("run");
        (app, sent, home)
    };

    for fullscreen in [false, true] {
        {
            let (mut app, _sent, _home) = setup(fullscreen);
            type_text(&mut app, "original");
            app.handle(key(KeyCode::Enter, Modifiers::CTRL));
            app.handle(plain(KeyCode::Esc));
            app.handle(plain(KeyCode::End));
            app.handle(key(KeyCode::Char('u'), Modifiers::CTRL));
            assert!(app.composer.is_empty());
            app.run_command("timeline", "");
            assert!(matches!(app.prompt, Some(Prompt::Timeline(_))));
            app.apply(Update::Stopped { error: None });
            assert!(
                app.composer.is_empty(),
                "queued behind prompt fullscreen={fullscreen}: prompt keeps composer empty"
            );
            assert!(!app.switch_would_strand_drafts());
            let saved = app
                .save_device_draft()
                .expect("single queued unsent snapshot must migrate across device switch");
            let (mut next, _next_sent, _next_home) = isolated_line_app(fullscreen);
            next.restore_device_draft(saved);
            assert_eq!(next.composer.text(), "original");
        }

        {
            let (mut app, _sent, _home) = setup(fullscreen);
            type_text(&mut app, "original");
            app.handle(key(KeyCode::Enter, Modifiers::CTRL));
            app.handle(plain(KeyCode::Esc));
            app.handle(plain(KeyCode::Home));
            app.handle(plain(KeyCode::Up));
            app.handle(plain(KeyCode::Up));
            app.handle(key(KeyCode::Char('p'), Modifiers::CTRL));
            type_text(&mut app, "branch");
            app.handle(plain(KeyCode::Tab));
            type_text(&mut app, "temporary");
            app.apply(Update::Stopped { error: None });
            app.handle(plain(KeyCode::Esc));
            assert_eq!(app.composer.text(), "baseline");
            assert!(
                app.switch_would_strand_drafts(),
                "active plus queued fullscreen={fullscreen}: device switch must block"
            );
        }

        {
            let (mut app, _sent, _home) = setup(fullscreen);
            type_text(&mut app, "first-unsent");
            app.handle(key(KeyCode::Enter, Modifiers::CTRL));
            app.handle(plain(KeyCode::Esc));
            app.handle(plain(KeyCode::Home));
            app.handle(plain(KeyCode::Up));
            assert_eq!(app.composer.text(), "run");
            app.apply(Update::Stopped { error: None });

            app.handle(key(KeyCode::Enter, Modifiers::CTRL));
            app.handle(plain(KeyCode::Esc));
            app.handle(plain(KeyCode::Home));
            app.handle(plain(KeyCode::Up));
            assert_eq!(app.composer.text(), "baseline");
            app.apply(Update::Stopped { error: None });

            app.run_command("timeline", "");
            app.composer.clear();
            assert!(app.composer.is_empty());
            assert!(
                app.switch_would_strand_drafts(),
                "two queued drafts fullscreen={fullscreen}: device switch must block"
            );
            app.handle(plain(KeyCode::Esc));
            assert_eq!(
                app.composer.text(),
                "first-unsent",
                "two queued drafts fullscreen={fullscreen}: FIFO first restore"
            );
            app.handle(plain(KeyCode::End));
            app.handle(key(KeyCode::Char('u'), Modifiers::CTRL));
            assert_eq!(
                app.composer.text(),
                "run",
                "two queued drafts fullscreen={fullscreen}: FIFO second restore"
            );
            app.handle(plain(KeyCode::Down));
            assert!(app.composer.is_empty());
        }

        {
            let (mut app, _sent, _home) = setup(fullscreen);
            type_text(&mut app, "original");
            app.handle(key(KeyCode::Enter, Modifiers::CTRL));
            app.handle(plain(KeyCode::Esc));
            app.handle(plain(KeyCode::Home));
            app.handle(plain(KeyCode::Up));
            app.handle(plain(KeyCode::Up));
            app.handle(key(KeyCode::Char('p'), Modifiers::CTRL));
            type_text(&mut app, "branch");
            app.handle(plain(KeyCode::Tab));
            type_text(&mut app, "temporary");
            app.apply(Update::Stopped { error: None });
            app.handle(plain(KeyCode::Esc));
            assert_eq!(app.composer.text(), "baseline");

            app.switch_session("s2".into(), SwitchKind::Resumed);
            assert!(app.composer.is_empty());
            assert!(!app.switch_would_strand_drafts());
            type_text(&mut app, "new session");
            app.handle(plain(KeyCode::End));
            app.handle(key(KeyCode::Char('u'), Modifiers::CTRL));
            assert!(
                app.composer.is_empty(),
                "session switch fullscreen={fullscreen}: old unsent snapshot must not leak"
            );
        }
    }
}

#[test]
pub(super) fn leave_send_now_composer_clears_history_saved_draft_on_quote() {
    let key = |code, mods| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, mods));
    let plain = |code| key(code, Modifiers::NONE);
    let type_text = |app: &mut App, text: &str| {
        for c in text.chars() {
            app.handle(plain(KeyCode::Char(c)));
        }
    };

    for fullscreen in [false, true] {
        let (mut app, sent, _home) = isolated_line_app(fullscreen);
        app.apply(Update::Snapshot(Box::new(line_title_snapshot(true, true))));
        app.composer.push_history("baseline");
        app.composer.push_history("run");

        type_text(&mut app, "unsaved");
        app.handle(plain(KeyCode::Home));
        app.handle(plain(KeyCode::Up));
        assert_eq!(app.composer.text(), "run");
        app.handle(key(KeyCode::Enter, Modifiers::CTRL));

        app.quote_into_composer("quoted");
        assert!(app.composer.text().contains("> quoted"));
        app.handle(plain(KeyCode::End));
        app.handle(plain(KeyCode::Down));
        assert!(
            app.composer.is_empty(),
            "quote detach fullscreen={fullscreen}: exiting history must not restore stale saved_draft"
        );

        let before = sent.borrow().len();
        app.apply(Update::Stopped { error: None });
        let after = sent.borrow();
        assert!(
            matches!(
                &after[before..],
                [Command::Submit {
                    text,
                    mode: SubmitMode::Queue,
                    ..
                }] if text == "run"
            ),
            "quote detach fullscreen={fullscreen}: {}",
            describe(&after[before..]).join(", ")
        );
        assert!(app.composer.is_empty());
    }
}

#[test]
pub(super) fn reconnecting_line_title_and_update_request_draft_preserve_send_now_snapshots() {
    let key = |code, mods| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, mods));
    let plain = |code| key(code, Modifiers::NONE);
    let type_text = |app: &mut App, text: &str| {
        for c in text.chars() {
            app.handle(plain(KeyCode::Char(c)));
        }
    };

    for fullscreen in [false, true] {
        let (mut app, _sent, _home) = isolated_line_app(fullscreen);
        app.apply(Update::Snapshot(Box::new(line_title_snapshot(true, true))));
        app.draft_line(None, 4, "");
        app.apply(Update::Reconnecting);
        type_text(&mut app, "/kept");
        assert!(
            !app.composer.palette_open(),
            "line_draft during reconnecting must suppress slash trigger"
        );
        assert_eq!(app.composer.text(), "/kept");
        app.handle(plain(KeyCode::Tab));
        assert!(app.line_title_focused());
        type_text(&mut app, "Title");
        assert_eq!(app.line_title.text(), "Title");
        assert_eq!(app.composer.text(), "/kept");
        app.handle(plain(KeyCode::Tab));
        assert!(!app.line_title_focused());

        let (mut app, _sent, _home) = isolated_line_app(fullscreen);
        app.apply(Update::Snapshot(Box::new(line_title_snapshot(true, true))));
        type_text(&mut app, "detached send-now");
        app.handle(key(KeyCode::Enter, Modifiers::CTRL));
        assert!(app.detach_send_now_for_overlay());
        app.composer.clear();
        let drafts = app
            .capture_update_drafts()
            .expect("detached send-now draft captured");
        assert!(drafts.composer.is_none());
        assert_eq!(drafts.unsent_send_now.len(), 1);
        assert_eq!(
            crate::ui::composer::SavedDraft::from_snapshot(drafts.unsent_send_now[0].clone())
                .text(),
            "detached send-now"
        );

        app.apply(Update::Upgrade(crate::commands::update::Offer {
            current: "0.1.0-alpha.27".into(),
            version: "0.1.0-alpha.28".into(),
            manual: "dima update".into(),
            direct: true,
        }));
        app.apply(Update::Stopped {
            error: Some("stopped".into()),
        });
        assert!(app.composer.is_empty());
        assert_eq!(app.unsent_send_now.len(), 1);
        let drafts = app
            .capture_update_drafts()
            .expect("queued send-now draft captured");
        assert!(drafts.composer.is_none());
        assert_eq!(drafts.unsent_send_now.len(), 1);
        assert_eq!(
            crate::ui::composer::SavedDraft::from_snapshot(drafts.unsent_send_now[0].clone())
                .text(),
            "detached send-now"
        );

        app.set_draft("active composer");
        let drafts = app
            .capture_update_drafts()
            .expect("active and queued send-now drafts captured");
        assert_eq!(
            drafts.composer.as_ref().map(|draft| {
                crate::ui::composer::SavedDraft::from_snapshot(draft.clone())
                    .text()
                    .to_owned()
            }),
            Some("active composer".to_owned())
        );
        assert_eq!(drafts.unsent_send_now.len(), 1);
        assert_eq!(
            crate::ui::composer::SavedDraft::from_snapshot(drafts.unsent_send_now[0].clone())
                .text(),
            "detached send-now"
        );
    }
}

#[test]
pub(super) fn update_drafts_preserve_multiple_simultaneous_drafts_across_restart() {
    let key = |code, mods| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, mods));
    let plain = |code| key(code, Modifiers::NONE);
    let type_text = |app: &mut App, text: &str| {
        for c in text.chars() {
            app.handle(plain(KeyCode::Char(c)));
        }
    };

    for fullscreen in [false, true] {
        let (mut app, _sent, _home) = isolated_line_app(fullscreen);
        app.apply(Update::Snapshot(Box::new(line_title_snapshot(true, true))));

        // 1. Detached send-now + Stopped while another draft stays in composer -> queued in unsent_send_now.
        type_text(&mut app, "queued oldest");
        app.handle(key(KeyCode::Enter, Modifiers::CTRL));
        assert!(app.detach_send_now_for_overlay());
        app.composer.set_draft("holder");
        app.apply(Update::Stopped {
            error: Some("stopped".into()),
        });
        assert_eq!(app.unsent_send_now.len(), 1);
        app.composer.clear();

        // 2. Running again with a detached send-now draft (restore_on_return: true).
        app.apply(Update::Snapshot(Box::new(line_title_snapshot(true, true))));
        type_text(&mut app, "detached send-now");
        app.handle(key(KeyCode::Enter, Modifiers::CTRL));
        assert!(app.detach_send_now_for_overlay());
        app.composer.clear();

        // 3. Stashed palette draft + foreground composer draft with mid-string cursor.
        app.palette_stash = Some(SavedDraft::from_snapshot(
            crate::ui::update_drafts::DraftSnapshot::plain_text("palette stashed".into()),
        ));
        type_text(&mut app, "active draft");
        app.handle(plain(KeyCode::Left));
        app.handle(plain(KeyCode::Left));

        let captured = app
            .capture_update_drafts()
            .expect("multiple update drafts captured");
        let encoded = captured.encode().expect("encode update drafts");
        let decoded = UpdateDrafts::decode(&encoded).expect("decode update drafts");

        let (mut resumed, sent, _resumed_home) = isolated_line_app(fullscreen);
        resumed.startup_draft = Some(decoded);
        resumed.switches.begin(SwitchKind::Resumed);
        resumed.apply(Update::Switched {
            session_id: "s1".into(),
            kind: SwitchKind::Resumed,
            cwd: None,
        });
        let mut next_snap = line_title_snapshot(true, false);
        next_snap.projection_id = 42;
        resumed.apply(Update::Snapshot(Box::new(next_snap)));

        // Cursor position was preserved inside active draft.
        assert_eq!(resumed.composer.text(), "active draft");
        type_text(&mut resumed, "X");
        assert_eq!(resumed.composer.text(), "active draXft");

        // Submit every restored draft in order: composer -> palette_stash -> detached -> queued.
        let before = sent.borrow().len();
        resumed.handle(plain(KeyCode::Enter));
        assert_eq!(resumed.composer.text(), "palette stashed");
        resumed.handle(plain(KeyCode::Enter));
        assert_eq!(resumed.composer.text(), "detached send-now");
        resumed.handle(plain(KeyCode::Enter));
        assert_eq!(resumed.composer.text(), "queued oldest");
        resumed.handle(plain(KeyCode::Enter));
        assert!(resumed.composer.is_empty());

        let submitted: Vec<String> = sent.borrow()[before..]
            .iter()
            .filter_map(|cmd| match cmd {
                Command::Submit { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            submitted,
            vec![
                "active draXft",
                "palette stashed",
                "detached send-now",
                "queued oldest",
            ],
            "fullscreen={fullscreen}: every unsent draft must restore and submit in order"
        );
    }
}

#[test]
pub(super) fn update_drafts_preserve_branch_line_draft_title_and_palette_line_stash_across_restart()
{
    let key = |code, mods| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, mods));
    let plain = |code| key(code, Modifiers::NONE);
    let type_text = |app: &mut App, text: &str| {
        for c in text.chars() {
            app.handle(plain(KeyCode::Char(c)));
        }
    };

    for fullscreen in [false, true] {
        // Case 1: Active line_draft + line_title focused on Title + queued send-now draft.
        let (mut app, _sent, _home) = isolated_line_app(fullscreen);
        app.apply(Update::Snapshot(Box::new(line_title_snapshot(true, true))));
        type_text(&mut app, "queued follow-up");
        app.handle(key(KeyCode::Enter, Modifiers::CTRL));
        assert!(app.detach_send_now_for_overlay());
        app.composer.clear();
        app.draft_line(None, 4, "branch task");
        app.apply(Update::Stopped {
            error: Some("stopped".into()),
        });
        assert_eq!(app.unsent_send_now.len(), 1);
        app.handle(plain(KeyCode::Tab));
        assert!(app.line_title_focused());
        type_text(&mut app, "My Title");
        app.handle(plain(KeyCode::Left));

        let captured = app
            .capture_update_drafts()
            .expect("line draft and title captured");
        let decoded = UpdateDrafts::decode(&captured.encode().unwrap()).unwrap();

        let (mut resumed, sent, _resumed_home) = isolated_line_app(fullscreen);
        resumed.startup_draft = Some(decoded);
        resumed.switches.begin(SwitchKind::Resumed);
        resumed.apply(Update::Switched {
            session_id: "s1".into(),
            kind: SwitchKind::Resumed,
            cwd: None,
        });
        let mut snap = line_title_snapshot(true, false);
        snap.projection_id = 99;
        resumed.apply(Update::Snapshot(Box::new(snap)));

        assert!(resumed.line_title_focused());
        assert_eq!(resumed.line_title.text(), "My Title");
        assert_eq!(resumed.composer.text(), "branch task");
        assert_eq!(
            resumed.line_draft.as_ref().map(|d| d.projection_id),
            Some(99)
        );
        // Typing continues at restored cursor inside line_title.
        type_text(&mut resumed, "X");
        assert_eq!(resumed.line_title.text(), "My TitlXe");

        // Submit via Enter sends OpenLine with rebound projection_id and pops queued draft.
        let before = sent.borrow().len();
        resumed.handle(plain(KeyCode::Enter));
        assert!(matches!(
            &sent.borrow()[before..],
            [Command::OpenLine {
                projection_id: 99,
                prompt,
                title: Some(title),
                ..
            }] if prompt == "branch task" && title == "My TitlXe"
        ));
        assert!(resumed.line_draft.is_none());
        assert!(resumed.line_title.is_empty());
        assert_eq!(resumed.composer.text(), "queued follow-up");

        // Case 2: Ctrl+P -> /update while drafting a branch line with title.
        let (mut app, _sent, _home) = isolated_line_app(fullscreen);
        app.apply(Update::Snapshot(Box::new(line_title_snapshot(true, false))));
        app.draft_line(None, 4, "stashed line task");
        app.handle(plain(KeyCode::Tab));
        type_text(&mut app, "Palette Title");
        app.handle(plain(KeyCode::Tab));
        app.handle(key(KeyCode::Char('p'), Modifiers::CTRL));
        assert!(app.composer.palette_open());
        app.composer.clear();
        app.prompt = None;

        let captured = app
            .capture_update_drafts()
            .expect("palette line stash captured");
        let decoded = UpdateDrafts::decode(&captured.encode().unwrap()).unwrap();

        let (mut resumed, sent, _resumed_home) = isolated_line_app(fullscreen);
        resumed.startup_draft = Some(decoded);
        resumed.switches.begin(SwitchKind::Resumed);
        resumed.apply(Update::Switched {
            session_id: "s1".into(),
            kind: SwitchKind::Resumed,
            cwd: None,
        });
        let mut snap = line_title_snapshot(true, false);
        snap.projection_id = 77;
        resumed.apply(Update::Snapshot(Box::new(snap)));

        assert_eq!(resumed.composer.text(), "stashed line task");
        assert_eq!(resumed.line_title.text(), "Palette Title");
        assert!(!resumed.line_title_focused());
        assert_eq!(
            resumed.line_draft.as_ref().map(|d| d.projection_id),
            Some(77)
        );
        let before = sent.borrow().len();
        resumed.handle(plain(KeyCode::Enter));
        assert!(matches!(
            &sent.borrow()[before..],
            [Command::OpenLine {
                projection_id: 77,
                prompt,
                title: Some(title),
                ..
            }] if prompt == "stashed line task" && title == "Palette Title"
        ));

        // Case 3: Unsupported title on restarted daemon resets focus to Task cleanly.
        let mut decoded = UpdateDrafts::decode(&captured.encode().unwrap()).unwrap();
        if let Some(stash) = &mut decoded.palette_line_stash
            && let Some(title) = &mut stash.line_title
        {
            title.focus = LineField::Title;
        }
        let (mut unsupported, sent, _home) = isolated_line_app(fullscreen);
        unsupported.startup_draft = Some(decoded);
        unsupported.switches.begin(SwitchKind::Resumed);
        unsupported.apply(Update::Switched {
            session_id: "s1".into(),
            kind: SwitchKind::Resumed,
            cwd: None,
        });
        unsupported.apply(Update::Snapshot(Box::new(line_title_snapshot(
            false, false,
        ))));
        assert!(!unsupported.line_title_focused());
        assert_eq!(unsupported.composer.text(), "stashed line task");
        let before = sent.borrow().len();
        unsupported.handle(plain(KeyCode::Enter));
        assert!(matches!(
            &sent.borrow()[before..],
            [Command::OpenLine {
                prompt,
                title: None,
                ..
            }] if prompt == "stashed line task"
        ));
    }
}

pub(super) fn focus_snapshot(focus: &str, revision: u64, projection_id: u64) -> ViewSnapshot {
    ViewSnapshot {
        session_id: "s1".into(),
        projection_id,
        focus: focus.into(),
        focus_reset_revision: revision,
        branch_create_title: true,
        ..ViewSnapshot::default()
    }
}

#[test]
pub(super) fn automatic_default_follow_keeps_an_open_line_draft_and_other_focus_changes_clear_it() {
    let key = |code, mods| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, mods));
    let plain = |code| key(code, Modifiers::NONE);
    let (mut app, sent, _home) = isolated_line_app(true);
    app.apply(Update::Snapshot(Box::new(focus_snapshot("line-1", 0, 7))));
    app.draft_line(None, 4, "task body");
    app.line_title.paste("Title");

    app.handle(key(KeyCode::Char('p'), Modifiers::CTRL));
    app.apply(Update::Snapshot(Box::new(focus_snapshot("line-2", 0, 8))));
    app.handle(plain(KeyCode::Esc));
    let before = sent.borrow().len();
    app.handle(plain(KeyCode::Enter));
    assert!(matches!(
        &sent.borrow()[before..],
        [Command::OpenLine {
            parent,
            at,
            prompt,
            title,
            ..
        }] if parent == "line-1"
            && *at == 4
            && prompt == "task body"
            && title.as_deref() == Some("Title")
    ));

    app.draft_line(None, 4, "manual body");
    app.line_title.paste("Manual");
    app.apply(Update::Snapshot(Box::new(focus_snapshot("line-3", 1, 9))));
    assert!(app.line_draft.is_none());
    assert!(app.line_title.is_empty());

    app.draft_line(None, 4, "kept body");
    app.line_title.paste("Kept");
    app.apply(Update::LineRefusal {
        projection_id: 9,
        branch_id: "line-2".into(),
        text: "already default".into(),
    });
    app.apply(Update::Snapshot(Box::new(focus_snapshot("line-2", 1, 9))));
    assert_eq!(app.line_draft.as_ref().map(|draft| draft.at), Some(4));
    assert_eq!(app.line_title.text(), "Kept");
    let before = sent.borrow().len();
    app.handle(plain(KeyCode::Enter));
    assert!(matches!(
        &sent.borrow()[before..],
        [Command::OpenLine { prompt, title, .. }]
            if prompt == "kept body" && title.as_deref() == Some("Kept")
    ));

    app.draft_line(None, 4, "fallback body");
    app.line_title.paste("Fallback");
    app.apply(Update::Snapshot(Box::new(focus_snapshot("line-1", 2, 10))));
    assert!(app.line_draft.is_none());
    assert!(app.line_title.is_empty());
}
