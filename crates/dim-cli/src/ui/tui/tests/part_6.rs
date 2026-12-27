use super::*;

#[test]
pub(super) fn send_now_puts_an_image_only_message_after_the_text_without_a_gap() {
    let ctrl_enter = || InputEvent::Key(KeyEvent::new(KeyCode::Enter, Modifiers::CTRL));
    let (mut app, sent, home) = session_with_queue(true, &[("a", "first"), ("b", "image")]);
    app.composer.set_accepts_images(true);
    app.handle(ctrl_enter());
    app.apply(Update::Withdrawn(dim_agent_types::UserInput {
        content: vec![dim_agent_types::ContentBlock::Text {
            text: "first".into(),
        }],
    }));
    let path = home.path().join("screen.png");
    wide_png(&path, 32);
    let image = crate::ui::composer::read_planned(&app.composer.plan_files(&[path]).unwrap())
        .unwrap()
        .remove(0)
        .unwrap();
    app.apply(Update::Withdrawn(dim_agent_types::UserInput {
        content: vec![image.block()],
    }));
    assert_eq!(
        app.composer.text(),
        "first\n[Image]",
        "the image follows the text on the next line, with no blank line"
    );
    app.apply(Update::Stopped { error: None });
    let sent_now = sent.borrow();
    assert!(
        matches!(
            &sent_now[3..],
            [Command::SubmitDraft { parts, mode: SubmitMode::Queue, .. }]
                if matches!(parts.as_slice(), [DraftPart::Text(text), DraftPart::Block(dim_agent_types::ContentBlock::Image { .. })] if text == "first\n")
        ),
        "the message is the text then the image, with no blank text: {}",
        describe(&sent_now).join(", ")
    );
}

#[test]
pub(super) fn a_send_key_keeps_the_draft_while_a_send_now_settles() {
    let ctrl_enter = || InputEvent::Key(KeyEvent::new(KeyCode::Enter, Modifiers::CTRL));
    let ctrl_s = || InputEvent::Key(KeyEvent::new(KeyCode::Char('s'), Modifiers::CTRL));
    for (mode, label) in [
        (SubmitMode::Steer, "steer: Ctrl+S submits"),
        (SubmitMode::Queue, "queue: Ctrl+S steers"),
    ] {
        let (mut app, sent, home) = session_with_queue(true, &[("a", "first")]);
        app.default_send_mode = mode;
        app.composer.set_accepts_images(true);
        typed(&mut app, "and then");
        let path = home.path().join("screen.png");
        wide_png(&path, 32);
        let image = crate::ui::composer::read_planned(&app.composer.plan_files(&[path]).unwrap())
            .unwrap()
            .remove(0)
            .unwrap();
        app.composer.attach_image(image).unwrap();
        let before = app.composer.text().to_owned();

        app.handle(ctrl_enter());
        let during = sent.borrow().len();
        app.handle(ctrl_s());
        assert_eq!(
            sent.borrow().len(),
            during,
            "{label}: Ctrl+S sends nothing while the stop settles: {}",
            describe(&sent.borrow()).join(", ")
        );
        assert_eq!(app.composer.text(), before, "{label}: the text is kept");
        assert_eq!(
            app.composer.text(),
            before,
            "{label}: the image marker is still in the draft"
        );
        let notice = app.notice.as_ref().map(|(text, _)| text.as_str());
        assert!(
            notice.is_some_and(|text| text.contains("still stopping the run")),
            "{label}: the refused key says why: {notice:?}"
        );

        app.apply(Update::Withdrawn(dim_agent_types::UserInput {
            content: vec![dim_agent_types::ContentBlock::Text {
                text: "first".into(),
            }],
        }));
        app.apply(Update::Stopped { error: None });
        let sent_now = sent.borrow();
        let submitted = &sent_now[2..];
        assert_eq!(
            submitted.len(),
            1,
            "{label}: exactly one submit: {}",
            describe(&sent_now).join(", ")
        );
        assert!(
            matches!(
                submitted,
                [Command::SubmitDraft { parts, mode: SubmitMode::Queue, .. }]
                    if matches!(
                        parts.as_slice(),
                        [
                            DraftPart::Text(all),
                            DraftPart::Block(ContentBlock::Image { .. })
                        ] if all == "first\nand then "
                    )
            ),
            "{label}: the recalled text, the draft and its image: {}",
            describe(submitted).join(", ")
        );
    }
}

#[test]
pub(super) fn a_modified_enter_keeps_the_draft_while_a_send_now_settles() {
    let ctrl_enter = || InputEvent::Key(KeyEvent::new(KeyCode::Enter, Modifiers::CTRL));
    let super_enter = || InputEvent::Key(KeyEvent::new(KeyCode::Enter, Modifiers::SUPER));
    let (mut app, sent, home) = session_with_queue(true, &[("a", "first")]);
    app.composer.set_accepts_images(true);
    typed(&mut app, "and then");
    let path = home.path().join("screen.png");
    wide_png(&path, 32);
    let image = crate::ui::composer::read_planned(&app.composer.plan_files(&[path]).unwrap())
        .unwrap()
        .remove(0)
        .unwrap();
    app.composer.attach_image(image).unwrap();
    let before = app.composer.text().to_owned();

    app.handle(ctrl_enter());
    let during = describe(&sent.borrow());
    app.handle(super_enter());
    assert_eq!(
        describe(&sent.borrow()),
        during,
        "SUPER+Enter sends nothing while the stop settles"
    );
    assert_eq!(app.composer.text(), before, "the text and image are kept");
    let notice = app.notice.as_ref().map(|(text, _)| text.as_str());
    assert!(
        notice.is_some_and(|text| text.contains("still stopping the run")),
        "the refused key says why: {notice:?}"
    );

    app.apply(Update::Withdrawn(dim_agent_types::UserInput {
        content: vec![dim_agent_types::ContentBlock::Text {
            text: "first".into(),
        }],
    }));
    app.apply(Update::Stopped { error: None });
    let sent_now = sent.borrow();
    assert!(
        matches!(
            &sent_now[2..],
            [Command::SubmitDraft { parts, mode: SubmitMode::Queue, .. }]
                if matches!(
                    parts.as_slice(),
                    [
                        DraftPart::Text(all),
                        DraftPart::Block(ContentBlock::Image { .. })
                    ] if all == "first\nand then "
                )
        ),
        "one submit carries the recalled message, the text and its image: {}",
        describe(&sent_now).join(", ")
    );
}

#[test]
pub(super) fn the_send_guard_refuses_exactly_the_keys_the_composer_submits_with() {
    #[derive(Clone, Copy, Debug)]
    enum State {
        Draft,
        Hidden,
        Row,
        NoRow,
        Picker,
    }

    let states = [
        State::Draft,
        State::Hidden,
        State::Row,
        State::NoRow,
        State::Picker,
    ];
    let state = |state: State| {
        let (mut app, sent, home) = session_with_queue(true, &[]);
        match state {
            State::Draft => typed(&mut app, "draft"),
            State::Hidden => app.composer.set_command_draft("/fast"),
            State::Row => app.composer.set_command_draft("/"),
            State::NoRow => app.composer.set_command_draft("/zzz"),
            State::Picker => app.composer.set_draft("look @/"),
        }
        (app, sent, home)
    };
    let modifiers = [
        (Modifiers::SHIFT, "SHIFT"),
        (Modifiers::ALT, "ALT"),
        (Modifiers::CTRL, "CTRL"),
        (Modifiers::SUPER, "SUPER"),
    ];
    let label = |mods: Modifiers| {
        let held: Vec<&str> = modifiers
            .iter()
            .filter(|(bit, _)| mods.contains(*bit))
            .map(|(_, name)| *name)
            .collect();
        if held.is_empty() {
            "none".to_owned()
        } else {
            held.join("+")
        }
    };
    let mut enters = Vec::new();
    for bits in 0..16u8 {
        let mods = Modifiers(bits);
        if mods == Modifiers::CTRL {
            continue;
        }
        enters.push((
            format!("Enter {}", label(mods)),
            KeyEvent::new(KeyCode::Enter, mods),
        ));
    }
    let ctrl_s = (
        "Ctrl+S".to_owned(),
        KeyEvent::new(KeyCode::Char('s'), Modifiers::CTRL),
    );
    let ctrl_j = (
        "Ctrl+J".to_owned(),
        KeyEvent::new(KeyCode::Char('j'), Modifiers::CTRL),
    );
    let mut checks = 0;
    let per_state = enters.len()
        + 2
        + enters
            .iter()
            .filter(|(_, key)| !key.mods.contains(Modifiers::CTRL))
            .count()
        + 2;

    for which in states {
        let mut keys = enters.clone();
        keys.push(ctrl_s.clone());
        keys.push(ctrl_j.clone());
        for (name, key) in &keys {
            let (mut app, _sent, _home) = state(which);
            if matches!(which, State::NoRow) {
                assert!(
                    app.composer.palette_open() && app.composer.palette_rows().is_empty(),
                    "{which:?}: the palette is open with no row, so the palette \
                     leaves Enter to the editor"
                );
            }
            let submits = app.composer.submits(key);
            let acts = matches!(
                app.composer.handle_key(*key),
                ComposerOutcome::Submit(_)
                    | ComposerOutcome::SubmitDraft { .. }
                    | ComposerOutcome::Command { .. }
            );
            assert_eq!(
                submits,
                acts,
                "{which:?}: `submits` says {submits} for {name}, which {}",
                if acts {
                    "takes the draft out of the composer"
                } else {
                    "leaves it there"
                }
            );
            checks += 1;
        }

        let pending_keys: Vec<(String, KeyEvent)> = enters
            .iter()
            .filter(|(_, key)| !key.mods.contains(Modifiers::CTRL))
            .cloned()
            .chain(std::iter::once(ctrl_j.clone()))
            .collect();
        for (name, key) in pending_keys.iter().chain(std::iter::once(&ctrl_s)) {
            let (mut fresh, _sent, _home) = state(which);
            let submits = fresh.composer.submits(key);
            fresh.composer.handle_key(*key);
            let expected = fresh.composer.text().to_owned();

            let (mut app, sent, _home) = state(State::Draft);
            app.handle(InputEvent::Key(KeyEvent::new(
                KeyCode::Enter,
                Modifiers::CTRL,
            )));
            assert!(app.send_now.is_some(), "{which:?}: the gesture is pending");
            match which {
                State::Draft => {}
                State::Hidden => app.composer.set_command_draft("/fast"),
                State::Row => app.composer.set_command_draft("/"),
                State::NoRow => app.composer.set_command_draft("/zzz"),
                State::Picker => app.composer.set_draft("look @/"),
            }
            let during = describe(&sent.borrow());
            let before = app.composer.text().to_owned();
            let is_send_key = submits || key.code == KeyCode::Char('s');
            app.handle(InputEvent::Key(*key));
            checks += 1;
            if is_send_key {
                assert_eq!(
                    describe(&sent.borrow()),
                    during,
                    "{which:?}, {name}: a send key sends nothing while the stop settles"
                );
                assert_eq!(
                    app.composer.text(),
                    before,
                    "{which:?}, {name}: a send key keeps the draft whole"
                );
            } else {
                assert_eq!(
                    app.composer.text(),
                    expected,
                    "{which:?}, {name}: a key that sends nothing still does its job"
                );
            }
        }
    }
    assert_eq!(
        checks,
        states.len() * per_state,
        "the matrix covers every state and key"
    );
}

#[test]
pub(super) fn no_paste_starts_while_a_send_now_settles() {
    let ctrl_enter = || InputEvent::Key(KeyEvent::new(KeyCode::Enter, Modifiers::CTRL));
    let ctrl_v = || InputEvent::Key(KeyEvent::new(KeyCode::Char('v'), Modifiers::CTRL));
    for image in [false, true] {
        let (mut app, sent, home) = session_with_queue(true, &[]);
        app.composer.set_accepts_images(true);
        typed(&mut app, "draft");
        app.handle(ctrl_enter());
        if image {
            let path = home.path().join("late.png");
            wide_png(&path, 32);
            app.paste(path.to_string_lossy().into_owned());
            assert!(
                app.image_read.is_none(),
                "an image read must not start during the gesture"
            );
        } else {
            app.read_clipboard();
            assert!(
                app.clipboard.is_none(),
                "a clipboard read must not start during the gesture"
            );
        }
        let notice = app.notice.as_ref().map(|(text, _)| text.as_str());
        assert!(
            notice.is_some_and(|text| text.contains("paste again when the draft is sent")),
            "the refused paste says why: {notice:?}"
        );

        app.apply(Update::Stopped { error: None });
        assert_eq!(
            describe(&sent.borrow()[1..]),
            ["submit:queue:draft"],
            "the submit carries the draft as it was"
        );

        app.handle(ctrl_v());
        assert!(
            app.clipboard.is_some(),
            "Ctrl+V starts a read again once the draft is sent"
        );
    }
}

#[test]
pub(super) fn send_now_keeps_an_inline_image_on_its_line() {
    let ctrl_enter = || InputEvent::Key(KeyEvent::new(KeyCode::Enter, Modifiers::CTRL));
    for draft in ["", "and then"] {
        let (mut app, sent, home) = session_with_queue(true, &[("a", "inline")]);
        app.composer.set_accepts_images(true);
        let path = home.path().join("screen.png");
        wide_png(&path, 32);
        let image = crate::ui::composer::read_planned(&app.composer.plan_files(&[path]).unwrap())
            .unwrap()
            .remove(0)
            .unwrap();
        typed(&mut app, draft);
        app.handle(ctrl_enter());
        app.apply(Update::Withdrawn(dim_agent_types::UserInput {
            content: vec![
                dim_agent_types::ContentBlock::Text {
                    text: "see ".into(),
                },
                image.block(),
                dim_agent_types::ContentBlock::Text {
                    text: " here".into(),
                },
            ],
        }));
        let expected = if draft.is_empty() {
            "see [Image] here"
        } else {
            "see [Image] here\nand then"
        };
        let suffix = if draft.is_empty() {
            " here"
        } else {
            " here\nand then"
        };
        assert_eq!(
            app.composer.text(),
            expected,
            "the image stays inline in the recalled message"
        );
        app.apply(Update::Stopped { error: None });
        let sent_now = sent.borrow();
        assert!(
            matches!(
                &sent_now[2..],
                [Command::SubmitDraft { parts, mode: SubmitMode::Queue, .. }]
                    if matches!(
                        parts.as_slice(),
                        [
                            DraftPart::Text(see),
                            DraftPart::Block(ContentBlock::Image { .. }),
                            DraftPart::Text(here)
                        ] if see == "see " && here == suffix
                    )
            ),
            "the submitted message is the text, the image, then the text: {}",
            describe(&sent_now).join(", ")
        );
    }
}

#[test]
pub(super) fn ctrl_enter_rearms_a_send_now_after_the_run_shows_as_ended() {
    let ctrl_enter = || InputEvent::Key(KeyEvent::new(KeyCode::Enter, Modifiers::CTRL));
    let (mut app, sent, _home) = session_with_queue(true, &[]);
    typed(&mut app, "draft");
    app.handle(ctrl_enter());
    press(&mut app, KeyCode::Esc);
    let mut settled = app.snapshot.as_ref().unwrap().clone();
    settled.running = false;
    app.apply(Update::Snapshot(Box::new(settled)));
    assert!(!app.running(), "the run shows as ended");
    app.handle(ctrl_enter());
    assert_eq!(
        describe(&sent.borrow()),
        ["submit-now"],
        "the retry re-arms the stop in flight instead of sending another"
    );
    app.apply(Update::Stopped { error: None });
    let sent_now = sent.borrow();
    assert_eq!(
        describe(&sent_now[1..]),
        ["submit:queue:draft"],
        "the re-armed gesture submits once the stop replied"
    );
}

#[test]
pub(super) fn esc_then_ctrl_enter_rearms_the_one_stop_in_flight() {
    let ctrl_enter = || InputEvent::Key(KeyEvent::new(KeyCode::Enter, Modifiers::CTRL));
    let (mut app, sent, _home) = session_with_queue(true, &[]);
    typed(&mut app, "draft");
    app.handle(ctrl_enter());
    press(&mut app, KeyCode::Esc);
    assert_eq!(
        describe(&sent.borrow()),
        ["submit-now"],
        "Esc sends no second stop"
    );
    app.handle(ctrl_enter());
    assert_eq!(
        describe(&sent.borrow()),
        ["submit-now"],
        "the retry re-arms the stop in flight instead of sending another"
    );
    app.apply(Update::Stopped { error: None });
    let sent_now = sent.borrow();
    assert_eq!(
        describe(&sent_now[1..]),
        ["submit:queue:draft"],
        "the re-armed gesture submits once that stop settled"
    );
    assert_eq!(
        sent_now
            .iter()
            .filter(|command| {
                matches!(
                    command,
                    Command::Submit { .. } | Command::SubmitDraft { .. }
                )
            })
            .count(),
        1,
        "at most one submit"
    );
}

#[test]
pub(super) fn a_cancelled_stop_that_fails_keeps_the_draft() {
    let ctrl_enter = || InputEvent::Key(KeyEvent::new(KeyCode::Enter, Modifiers::CTRL));
    let (mut app, sent, _home) = session_with_queue(true, &[]);
    typed(&mut app, "draft");
    app.handle(ctrl_enter());
    press(&mut app, KeyCode::Esc);
    app.apply(Update::Stopped {
        error: Some("the stop failed".into()),
    });
    assert!(
        sent.borrow().iter().all(|command| !matches!(
            command,
            Command::Submit { .. } | Command::SubmitDraft { .. }
        )),
        "a cancelled submit sends nothing: {}",
        describe(&sent.borrow()).join(", ")
    );
    assert_eq!(app.composer.text(), "draft");
    assert!(
        app.notices
            .iter()
            .any(|notice| notice.contains("the stop failed")),
        "the failure is still shown: {:?}",
        app.notices
    );
}

#[test]
pub(super) fn a_retry_whose_stop_fails_submits_nothing() {
    let ctrl_enter = || InputEvent::Key(KeyEvent::new(KeyCode::Enter, Modifiers::CTRL));
    let (mut app, sent, _home) = session_with_queue(true, &[]);
    typed(&mut app, "draft");
    app.handle(ctrl_enter());
    press(&mut app, KeyCode::Esc);
    app.handle(ctrl_enter());
    app.apply(Update::Stopped {
        error: Some("the retry stop failed".into()),
    });
    assert!(
        sent.borrow().iter().all(|command| !matches!(
            command,
            Command::Submit { .. } | Command::SubmitDraft { .. }
        )),
        "no submit follows the retry's failed stop: {}",
        describe(&sent.borrow()).join(", ")
    );
    assert_eq!(app.composer.text(), "draft");
    assert!(
        app.notices
            .iter()
            .any(|notice| notice.contains("the retry stop failed")),
        "the failure is shown: {:?}",
        app.notices
    );
}

#[test]
pub(super) fn send_now_waits_for_a_pending_insertion() {
    let ctrl_enter = || InputEvent::Key(KeyEvent::new(KeyCode::Enter, Modifiers::CTRL));
    for image in [false, true] {
        let (mut app, sent, home) = session_with_queue(true, &[("a", "first")]);
        app.fullscreen = false;
        app.composer.set_accepts_images(true);
        let (clipboard_send, clipboard_receive) = std::sync::mpsc::channel();
        let (image_send, image_receive) = std::sync::mpsc::channel();
        let path = home.path().join("screen.png");
        wide_png(&path, 32);
        let plan = app.composer.plan_files(&[path]).unwrap();
        let images = crate::ui::composer::read_planned(&plan).unwrap();
        if image {
            app.image_read = Some(ImageRead {
                plan,
                receive: image_receive,
            });
        } else {
            app.clipboard = Some(ClipboardRead::Native(clipboard_receive));
        }
        typed(&mut app, "look");

        app.handle(ctrl_enter());
        assert!(
            sent.borrow().is_empty(),
            "send now must not withdraw or stop before the insertion lands"
        );
        let notice = if image {
            "Wait for the image insertion before sending"
        } else {
            "Wait for clipboard insertion before sending"
        };
        assert_eq!(
            app.notice.as_ref().map(|(text, _)| text.as_str()),
            Some(notice)
        );

        if image {
            image_send.send(Ok(images)).unwrap();
        } else {
            clipboard_send
                .send(Ok(crate::media::clipboard::Source::Text(" at this".into())))
                .unwrap();
        }
        app.tick();
        app.handle(ctrl_enter());
        assert_eq!(
            describe(&sent.borrow()),
            ["withdraw:a", "submit-now"],
            "the gesture goes once the insertion is in"
        );
    }
}

#[test]
pub(super) fn ctrl_s_waits_for_a_pending_insertion_too() {
    let (mut app, sent, _home) = session_with_queue(true, &[]);
    let (_send, receive) = std::sync::mpsc::channel();
    app.clipboard = Some(ClipboardRead::Native(receive));
    typed(&mut app, "look");
    app.handle(InputEvent::Key(KeyEvent::new(
        KeyCode::Char('s'),
        Modifiers::CTRL,
    )));
    assert!(
        sent.borrow().is_empty(),
        "Ctrl+S must not submit while the clipboard is being read"
    );
    assert_eq!(
        app.notice.as_ref().map(|(text, _)| text.as_str()),
        Some("Wait for clipboard insertion before sending")
    );
}

#[test]
pub(super) fn steering_waits_for_pending_clipboard_and_image_insertions() {
    for fullscreen in [false, true] {
        for image in [false, true] {
            let (mut app, sent, home) = session_with_queue(true, &[("a", "queued")]);
            app.fullscreen = fullscreen;
            app.composer.set_accepts_images(true);
            let (clipboard_send, clipboard_receive) = std::sync::mpsc::channel();
            let (image_send, image_receive) = std::sync::mpsc::channel();
            let path = home.path().join("screen.png");
            wide_png(&path, 32);
            let plan = app.composer.plan_files(&[path]).unwrap();
            let images = crate::ui::composer::read_planned(&plan).unwrap();
            if image {
                app.image_read = Some(ImageRead {
                    plan,
                    receive: image_receive,
                });
            } else {
                app.clipboard = Some(ClipboardRead::Native(clipboard_receive));
            }
            typed(&mut app, "look");
            for key in [
                KeyEvent::new(KeyCode::Enter, Modifiers::NONE),
                KeyEvent::new(KeyCode::Char('s'), Modifiers::CTRL),
            ] {
                app.handle(InputEvent::Key(key));
                assert!(
                    sent.borrow().is_empty(),
                    "pending insertion must hold sending"
                );
                assert_eq!(app.composer.text(), "look");
                let notice = if image {
                    "Wait for the image insertion before sending"
                } else {
                    "Wait for clipboard insertion before sending"
                };
                assert_eq!(
                    app.notice.as_ref().map(|(text, _)| text.as_str()),
                    Some(notice)
                );
            }
            if image {
                image_send.send(Ok(images)).unwrap();
            } else {
                clipboard_send
                    .send(Ok(crate::media::clipboard::Source::Text(" at this".into())))
                    .unwrap();
            }
            app.tick();
            press(&mut app, KeyCode::Enter);
            if image {
                assert!(matches!(
                    sent.borrow().as_slice(),
                    [Command::SubmitDraft { parts, mode: SubmitMode::Steer, .. }]
                        if matches!(parts.as_slice(), [DraftPart::Text(text), DraftPart::Block(dim_agent_types::ContentBlock::Image { .. })] if text == "look ")
                ));
            } else {
                assert_eq!(describe(&sent.borrow()), ["submit:steer:look at this"]);
            }
        }
    }
}

#[test]
pub(super) fn escape_withdraws_the_queue_before_the_stop_and_restores_the_drafts() {
    let (mut app, sent, _home) = session_with_queue(true, &[("a", "first"), ("b", "second")]);
    press(&mut app, KeyCode::Esc);
    assert_eq!(
        describe(&sent.borrow()),
        ["withdraw:a", "withdraw:b", "stop"]
    );
    assert!(app.composer.is_empty());
    app.apply(Update::Withdrawn(dim_agent_types::UserInput {
        content: vec![dim_agent_types::ContentBlock::Text {
            text: "first".into(),
        }],
    }));
    app.apply(Update::Withdrawn(dim_agent_types::UserInput {
        content: vec![dim_agent_types::ContentBlock::Text {
            text: "second".into(),
        }],
    }));
    assert_eq!(app.composer.text(), "first\nsecond");
}

#[test]
pub(super) fn ctrl_enter_withdraws_stops_and_submits_once_the_stop_settled() {
    let ctrl_enter = InputEvent::Key(KeyEvent::new(KeyCode::Enter, Modifiers::CTRL));
    for (fullscreen, parts) in [(false, false), (true, false), (true, true)] {
        let (mut app, sent, home) = session_with_queue(true, &[("a", "first"), ("b", "second")]);
        app.fullscreen = fullscreen;
        app.composer.set_accepts_images(true);
        typed(&mut app, "and then");
        if parts {
            let path = home.path().join("screen.png");
            wide_png(&path, 32);
            let plan = app.composer.plan_files(&[path]).unwrap();
            app.composer
                .attach_image(
                    crate::ui::composer::read_planned(&plan)
                        .unwrap()
                        .remove(0)
                        .unwrap(),
                )
                .unwrap();
        }
        app.handle(ctrl_enter.clone());
        assert_eq!(
            describe(&sent.borrow()),
            ["withdraw:a", "withdraw:b", "submit-now"],
            "the withdrawals reach the session before the stop, and the\n                 submit waits for its reply"
        );

        for (id, text) in [("first", "a"), ("second", "b")] {
            let _ = text;
            app.apply(Update::Withdrawn(dim_agent_types::UserInput {
                content: vec![dim_agent_types::ContentBlock::Text { text: id.into() }],
            }));
        }
        let expected = if parts {
            "first\nsecond\nand then [Image]"
        } else {
            "first\nsecond\nand then"
        };
        assert_eq!(
            app.composer.text(),
            expected,
            "recalled messages keep queue order, then the draft that was typed"
        );
        assert!(
            sent.borrow()
                .iter()
                .all(|command| !matches!(command, Command::Submit { .. })),
            "nothing is submitted while the stop settles"
        );
        press(&mut app, KeyCode::Enter);
        app.handle(ctrl_enter.clone());
        assert!(
            sent.borrow()
                .iter()
                .all(|command| !matches!(command, Command::Submit { .. })),
            "Enter and Ctrl+Enter send nothing while the stop settles"
        );

        app.apply(Update::Stopped { error: None });
        let sent_now = sent.borrow();
        let submitted = &sent_now[3..];
        assert_eq!(
            submitted.len(),
            1,
            "exactly one submit: {:?}",
            describe(&sent_now)
        );
        if parts {
            assert!(
                matches!(
                    submitted,
                    [Command::SubmitDraft { parts, mode: SubmitMode::Queue, .. }]
                        if matches!(parts.first(), Some(DraftPart::Text(text)) if text == "first\nsecond\nand then ")
                            && parts.iter().any(|part| matches!(part, DraftPart::Block(_)))
                ),
                "the recalled messages come first and the draft keeps its parts: {}",
                describe(submitted).join(", ")
            );
        } else {
            assert_eq!(
                describe(submitted),
                ["submit:queue:first\nsecond\nand then"],
                "recalled messages keep queue order ahead of the typed draft"
            );
        }
        drop(sent_now);
        assert!(app.composer.is_empty());
    }
}

#[test]
pub(super) fn a_failed_stop_keeps_the_combined_draft() {
    let (mut app, sent, _home) = session_with_queue(true, &[("a", "first")]);
    typed(&mut app, "and then");
    app.handle(InputEvent::Key(KeyEvent::new(
        KeyCode::Enter,
        Modifiers::CTRL,
    )));
    app.apply(Update::Withdrawn(dim_agent_types::UserInput {
        content: vec![dim_agent_types::ContentBlock::Text {
            text: "first".into(),
        }],
    }));
    app.apply(Update::Stopped {
        error: Some("the run would not stop".into()),
    });
    assert!(
        sent.borrow().iter().all(|command| !matches!(
            command,
            Command::Submit { .. } | Command::SubmitDraft { .. }
        )),
        "no submit follows a failed stop"
    );
    assert_eq!(app.composer.text(), "first\nand then");
    assert!(
        app.notices
            .iter()
            .any(|notice| notice.contains("the run would not stop")),
        "the failure is reported: {:?}",
        app.notices
    );
}

#[test]
pub(super) fn ctrl_enter_keeps_the_guards_enter_has() {
    let ctrl_enter = || InputEvent::Key(KeyEvent::new(KeyCode::Enter, Modifiers::CTRL));
    let (mut app, sent, _home) = session_with_queue(true, &[]);
    app.shell = Some(crate::ui::shell::Running::new("cargo test".into(), false));
    typed(&mut app, "!ls");
    app.handle(ctrl_enter());
    assert!(sent.borrow().is_empty(), "a running shell command holds it");
    assert_eq!(
        app.notice.as_ref().map(|(text, _)| text.as_str()),
        Some("A shell command is already running")
    );

    let (mut app, sent, _home) = session_with_queue(true, &[]);
    app.handle(ctrl_enter());
    assert!(
        sent.borrow().is_empty(),
        "an empty draft has nothing to send"
    );

    let (mut app, sent, _home) = session_with_queue(false, &[]);
    typed(&mut app, "idle draft");
    app.handle(ctrl_enter());
    assert_eq!(
        describe(&sent.borrow()),
        ["submit:queue:idle draft"],
        "idle, Ctrl+Enter submits as Enter does"
    );
}

#[test]
pub(super) fn shift_left_withdraws_the_newest_queued_message_into_the_draft() {
    let (mut app, sent, _home) = session_with_queue(true, &[("a", "first"), ("b", "second")]);
    let _ = app.handle(InputEvent::Key(crate::ui::terminal::KeyEvent::new(
        KeyCode::Left,
        Modifiers::SHIFT,
    )));
    assert_eq!(describe(&sent.borrow()), ["withdraw:b"]);
    assert!(app.composer.is_empty());
    app.apply(Update::Withdrawn(dim_agent_types::UserInput {
        content: vec![dim_agent_types::ContentBlock::Text {
            text: "second".into(),
        }],
    }));
    assert_eq!(app.composer.text(), "second");
}

#[test]
pub(super) fn a_preparing_draft_and_a_palette_draft_block_a_switch() {
    let (mut app, _sent, _home) = session_with_queue(false, &[]);
    app.session_id = "s1".into();
    app.composer.set_draft("second draft");
    app.palette_stash = app.composer.take_draft();
    assert!(!app.switch_would_strand_drafts());
    app.preparing_draft = Some(PreparingDraft {
        original: vec![DraftPart::Text("first draft".into())],
        line: app.target_line(),
        session: Origin::Session(app.session_id.clone()),
        cancel: tokio_util::sync::CancellationToken::new(),
    });
    assert!(app.switch_would_strand_drafts());
    let session = app.session_id.clone();
    let line = app.target_line();
    let parts = vec![DraftPart::Text("first draft".into())];
    app.preparing_draft.as_mut().unwrap().cancel.cancel();
    app.apply(Update::RemoteDraftPrepared {
        session,
        line,
        mode: SubmitMode::Queue,
        parts: parts.clone(),
        error: None,
    });
    assert!(app.preparing_draft.is_none());
    assert!(
        app.composer.text().contains("first draft"),
        "composer after settle: {:?}, retained: {:?}, notices: {:?}",
        app.composer.text(),
        app.retained_uploads.len(),
        app.notices
    );
    assert!(app.palette_stash.is_some());
    assert!(app.switch_would_strand_drafts());
}

#[test]
pub(super) fn dismissing_a_picker_keeps_a_restored_draft() {
    let (mut app, _sent, _home) = session_with_queue(false, &[]);
    app.session_id = "s1".into();
    app.composer.set_draft("second draft");
    app.palette_stash = app.composer.take_draft();
    app.composer.set_draft("first draft");
    app.palette_return = Some(("devices".into(), 0));
    app.restore_command_menu();
    assert_eq!(app.composer.text(), "first draft");
    assert!(app.palette_stash.is_some());
    assert!(app.palette_return.is_none());
    app.open_palette();
    assert_eq!(app.composer.text(), "first draft");
    assert!(app.palette_stash.is_some());
    assert!(
        app.notice
            .as_ref()
            .is_some_and(|(text, _)| text.contains("Two drafts"))
    );
}

#[test]
pub(super) fn an_upload_finished_after_a_handoff_or_cancel_cannot_submit() {
    for moved in [false, true] {
        let (mut app, sent, _home) = session_with_queue(true, &[]);
        app.session_id = "s1".into();
        let cancel = tokio_util::sync::CancellationToken::new();
        let original = vec![DraftPart::Text("original input".into())];
        let line = app.target_line();
        let session = if moved {
            "previous session".to_owned()
        } else {
            cancel.cancel();
            app.session_id.clone()
        };
        app.preparing_draft = Some(PreparingDraft {
            original,
            cancel,
            session: Origin::Session(session.clone()),
            line: line.clone(),
        });
        let committed = "confirmed file on the original target";
        app.apply(Update::RemoteDraftPrepared {
            session: session.clone(),
            line,
            mode: SubmitMode::Queue,
            parts: vec![DraftPart::Text(committed.into())],
            error: None,
        });
        assert!(sent.borrow().is_empty());
        if moved {
            assert!(app.composer.is_empty());
            app.session_id = session;
            let snapshot = app.snapshot.clone().unwrap();
            app.apply(Update::Snapshot(Box::new(snapshot)));
        }
        assert_eq!(app.composer.text(), committed);
    }
}

#[test]
pub(super) fn a_final_refusal_keeps_the_confirmed_attachment_on_its_original_line() {
    let (mut app, sent, _home) = session_with_queue(false, &[]);
    app.session_id = "s1".into();
    let line = app.target_line();
    let session = app.session_id.clone();
    let parts = vec![
        DraftPart::Text("before ".into()),
        DraftPart::Block(dim_agent_types::ContentBlock::Text {
            text: "[note](/stored/note)".into(),
        }),
        DraftPart::Block(dim_agent_types::ContentBlock::Image {
            source: dim_agent_types::ImageSource {
                file_id: Some("s1-image".into()),
                source_type: dim_agent_types::ImageSourceType::File,
                media_type: "image/png".into(),
                data: None,
                url: None,
            },
        }),
        DraftPart::Text(" after".into()),
    ];
    app.preparing_draft = Some(PreparingDraft {
        original: parts.clone(),
        line: line.clone(),
        session: Origin::Session(session.clone()),
        cancel: tokio_util::sync::CancellationToken::new(),
    });
    app.apply(Update::RemoteDraftPrepared {
        session,
        line: line.clone(),
        parts: parts.clone(),
        mode: SubmitMode::Queue,
        error: None,
    });
    let Some(Command::DeliverDraft {
        draft,
        reconcile: false,
    }) = sent.borrow_mut().pop()
    else {
        panic!("the prepared attachment should be sent once");
    };
    let mut snapshot = app.snapshot.clone().unwrap();
    app.apply(Update::Switched {
        session_id: "s2".into(),
        kind: SwitchKind::Resumed,
        cwd: None,
    });
    snapshot.session_id = "s2".into();
    app.apply(Update::Snapshot(Box::new(snapshot.clone())));
    app.apply(Update::DraftDelivery {
        id: draft.key.submission_id.clone(),
        result: Delivery::Refused("unreadable line".into()),
    });
    assert!(app.composer.is_empty());
    app.apply(Update::Switched {
        session_id: "s1".into(),
        kind: SwitchKind::Resumed,
        cwd: None,
    });
    snapshot.session_id = "s1".into();
    snapshot.focus = "other".into();
    app.apply(Update::Snapshot(Box::new(snapshot.clone())));
    assert!(app.composer.is_empty());
    snapshot.focus = line;
    app.apply(Update::Snapshot(Box::new(snapshot)));
    assert_eq!(
        app.composer.expanded_text(),
        "before [note](/stored/note) after"
    );
    app.composer.set_accepts_images(true);
    press(&mut app, KeyCode::Enter);
    assert!(
        matches!(sent.borrow().last(), Some(Command::SubmitDraft { parts: retry, .. }) if retry == &parts)
    );
}

#[test]
pub(super) fn failed_attachment_import_restores_a_retryable_draft() {
    use dim_agent_types::{ContentBlock, ImageSource, ImageSourceType};
    let (mut app, sent, _home) = session_with_queue(true, &[]);
    app.composer.set_accepts_images(true);
    let parts = vec![
        DraftPart::Text("look ".into()),
        DraftPart::Block(ContentBlock::Image {
            source: ImageSource {
                source_type: ImageSourceType::Base64,
                media_type: "image/png".into(),
                data: Some("aW1hZ2U=".into()),
                url: None,
                file_id: None,
            },
        }),
        DraftPart::Paste("pasted text\n".repeat(600)),
    ];
    app.apply(Update::DraftNotSent {
        parts: parts.clone(),
        message: "Import unavailable".into(),
    });
    assert!(
        sent.borrow().is_empty(),
        "restoring never submits automatically"
    );
    press(&mut app, KeyCode::Enter);
    assert!(matches!(
        sent.borrow().as_slice(),
        [Command::SubmitDraft { parts: restored, .. }] if restored == &parts
    ));
}

#[test]
pub(super) fn a_withdrawal_restores_the_operators_blocks_not_the_appended_context() {
    let (mut app, _sent, _home) = session_with_queue(true, &[]);
    app.apply(Update::Withdrawn(dim_agent_types::UserInput {
        content: vec![
            dim_agent_types::ContentBlock::Text {
                text: "Why does the parser stall?".into(),
            },
            dim_agent_types::ContentBlock::Text {
                text: "<dim-hooks kind=\"prompt-submit\">read src/parser.rs</dim-hooks>".into(),
            },
            dim_agent_types::ContentBlock::Text {
                text: "<dim-typed-by-the-operator>a second paragraph</dim-typed-by-the-operator>"
                    .into(),
            },
        ],
    }));
    assert_eq!(
        app.composer.text(),
        "Why does the parser stall?\n<dim-typed-by-the-operator>a second paragraph</dim-typed-by-the-operator>"
    );
}

#[test]
pub(super) fn enter_on_an_empty_draft_steers_like_ctrl_s() {
    let ctrl_s = || {
        InputEvent::Key(crate::ui::terminal::KeyEvent::new(
            KeyCode::Char('s'),
            Modifiers::CTRL,
        ))
    };
    for saved in [None, Some("queue")] {
        let (mut app, sent, home) = session_with_queue(true, &[("a", "first"), ("b", "second")]);
        if let Some(value) = saved {
            assert_eq!(
                crate::ui::config::write(home.path(), DEFAULT_SEND_MODE_KEY, value.into()),
                None
            );
            let theme = test_theme();
            let mut saved_app = App::new(
                Box::new(Recorder(sent.clone())),
                MarkdownRenderer::new(&theme),
                theme.palette,
                home.path().to_path_buf(),
                "/work".into(),
            );
            saved_app.apply(Update::Snapshot(Box::new(
                app.snapshot.take().expect("the run's snapshot"),
            )));
            app = saved_app;
        }
        assert_eq!(
            app.default_send_mode,
            saved.map_or(SubmitMode::Steer, |_| SubmitMode::Queue)
        );
        press(&mut app, KeyCode::Enter);
        app.handle(ctrl_s());
        let expected: &[&str] = if saved.is_some() {
            &["steer:a", "steer:a"]
        } else {
            &["steer:a"]
        };
        assert_eq!(
            describe(&sent.borrow()),
            expected,
            "saved {saved:?}: an empty draft steers the oldest queued message,\n                 and only queue mode gives Ctrl+S that same job"
        );
    }
}

#[test]
pub(super) fn escape_keeps_an_idle_draft() {
    let (mut app, sent, _home) = session_with_queue(false, &[]);
    typed(&mut app, "keep");
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.composer.text(), "keep");
    assert!(sent.borrow().is_empty());
}

#[test]
pub(super) fn a_command_runs_over_a_question_that_keeps_its_answers() {
    let (mut app, sent, _home) = asked();
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(
        selection(&app).as_deref(),
        Some(&["option 0".to_owned()][..])
    );

    press(&mut app, KeyCode::Char('/'));
    assert!(app.composer.palette_open(), "the palette opened over it");
    typed(&mut app, "usage");
    assert!(
        app.frame((80, 40))
            .live
            .iter()
            .any(|row| row.contains("Commands")),
        "the palette is drawn in the panel's place"
    );
    press(&mut app, KeyCode::Enter);
    assert!(
        matches!(sent.borrow().last(), Some(Command::Usage { .. })),
        "the palette ran /usage"
    );
    assert_eq!(
        selection(&app).as_deref(),
        Some(&["option 0".to_owned()][..]),
        "the question keeps its selection"
    );
    assert!(
        !sent
            .borrow()
            .iter()
            .any(|c| matches!(c, Command::AskAnswers { .. } | Command::AskCancel { .. })),
        "nothing was answered or declined"
    );
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Enter);
    match sent.borrow().last() {
        Some(Command::AskAnswers { answers, .. }) => assert_eq!(
            answers[0].selected,
            vec!["option 0".to_owned()],
            "the question answers with the selection it kept"
        ),
        _ => panic!("the question answers"),
    }
}

#[test]
pub(super) fn closing_the_palette_gives_the_keys_back_to_the_question() {
    let (mut app, sent, _home) = asked();
    press(&mut app, KeyCode::Char(' '));
    let ctrl_p = crate::ui::terminal::KeyEvent::new(KeyCode::Char('p'), Modifiers::CTRL);
    let _ = app.handle(InputEvent::Key(ctrl_p));
    assert!(app.composer.palette_open(), "Ctrl+P opened the palette");
    typed(&mut app, "mc");
    press(&mut app, KeyCode::Esc);
    assert!(app.composer.palette_open(), "Esc resets the query first");
    press(&mut app, KeyCode::Esc);
    assert!(!app.composer.palette_open(), "the second Esc closes it");
    assert!(matches!(&app.prompt, Some(Prompt::Ask(_))));
    assert_eq!(
        selection(&app).as_deref(),
        Some(&["option 0".to_owned()][..])
    );
    assert!(
        !sent
            .borrow()
            .iter()
            .any(|c| matches!(c, Command::AskCancel { .. })),
        "Esc in the palette does not decline"
    );

    press(&mut app, KeyCode::Esc);
    assert!(
        matches!(sent.borrow().last(), Some(Command::AskCancel { .. })),
        "Esc on the question still declines"
    );
}

#[test]
pub(super) fn an_argument_command_takes_its_argument_over_the_question() {
    use crate::model::view::TurnEnd;
    let (mut app, sent, _home) = asked_over(ViewSnapshot {
        ended: Some((8, TurnEnd::Completed)),
        ..ViewSnapshot::default()
    });
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::Char('/'));
    typed(&mut app, "branch");
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        app.composer.text(),
        "/branch ",
        "the row filled the command"
    );
    assert!(
        !app.composer.palette_open(),
        "the argument is not a palette"
    );

    typed(&mut app, "review the patch");
    assert_eq!(app.composer.text(), "/branch review the patch");
    let live = app.frame((80, 40)).live.join("\n");
    assert!(
        live.contains("/branch review the patch"),
        "the composer shows the argument where the palette was"
    );
    assert!(
        !live.contains("Which tall?"),
        "the question's panel stays hidden"
    );

    press(&mut app, KeyCode::Enter);
    assert!(app.composer.is_empty(), "the command ran");
    assert!(
        matches!(
            sent.borrow().last(),
            Some(Command::OpenLine { at: 8, prompt, .. })
                if prompt == "review the patch"
        ),
        "Enter ran the branch command with its prompt"
    );
    assert!(
        matches!(&app.prompt, Some(Prompt::Ask(_))),
        "the question is still pending"
    );
    assert_eq!(
        selection(&app).as_deref(),
        Some(&["option 0".to_owned()][..]),
        "it keeps its selection"
    );
}

#[test]
pub(super) fn a_space_after_a_command_keeps_its_argument_over_the_question() {
    let (mut app, sent, _home) = asked();
    press(&mut app, KeyCode::Char('/'));
    typed(&mut app, "mcp");
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(app.composer.text(), "/mcp ");
    typed(&mut app, "list");
    press(&mut app, KeyCode::Enter);
    assert!(
        matches!(sent.borrow().last(), Some(Command::Mcp(args)) if args == "list"),
        "the argument form ran /mcp with its argument"
    );
    assert!(matches!(&app.prompt, Some(Prompt::Ask(_))));
}

#[test]
pub(super) fn esc_in_the_argument_phase_returns_to_the_question() {
    let (mut app, sent, _home) = asked_over(ViewSnapshot {
        running: true,
        ..ViewSnapshot::default()
    });
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::Char('/'));
    typed(&mut app, "branch");
    press(&mut app, KeyCode::Enter);
    typed(&mut app, "half typed");
    press(&mut app, KeyCode::Esc);
    assert!(app.composer.is_empty(), "the command draft is cleared");
    assert!(
        matches!(&app.prompt, Some(Prompt::Ask(_))),
        "the question is still open"
    );
    assert_eq!(
        selection(&app).as_deref(),
        Some(&["option 0".to_owned()][..]),
        "it keeps its selection"
    );
    assert!(
        !sent
            .borrow()
            .iter()
            .any(|c| matches!(c, Command::AskCancel { .. } | Command::StopQuestion { .. })),
        "Esc did not decline the question or interrupt the turn"
    );

    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Enter);
    assert!(
        matches!(sent.borrow().last(), Some(Command::AskAnswers { .. })),
        "the keys are back with the question"
    );
}

#[test]
pub(super) fn backspacing_the_command_away_returns_to_the_question() {
    let (mut app, sent, _home) = asked();
    press(&mut app, KeyCode::Char('/'));
    typed(&mut app, "mcp");
    for _ in 0..4 {
        press(&mut app, KeyCode::Backspace);
    }
    assert!(app.composer.is_empty());
    press(&mut app, KeyCode::Esc);
    assert!(
        matches!(sent.borrow().last(), Some(Command::AskCancel { .. })),
        "Esc on the question declines it again"
    );
}

#[test]
pub(super) fn a_question_dropped_while_typing_keeps_the_command_draft() {
    let (mut app, sent, _home) = asked();
    press(&mut app, KeyCode::Char('/'));
    typed(&mut app, "mcp");
    press(&mut app, KeyCode::Char(' '));
    typed(&mut app, "list");
    assert_eq!(app.composer.text(), "/mcp list");

    app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        projection_id: 7,
        focus: "main".into(),
        ..ViewSnapshot::default()
    })));
    assert!(app.prompt.is_none(), "the question is gone");
    assert_eq!(app.composer.text(), "/mcp list", "the draft stays");
    press(&mut app, KeyCode::Enter);
    assert!(
        matches!(sent.borrow().last(), Some(Command::Mcp(args)) if args == "list"),
        "the composer runs the command it kept"
    );
}

#[test]
pub(super) fn a_panel_command_gives_the_question_back() {
    let (mut app, sent, _home) = asked();
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::Char('/'));
    typed(&mut app, "models");
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.prompt, Some(Prompt::Models(_))));
    assert!(matches!(sent.borrow().last(), Some(Command::ListModels)));

    press(&mut app, KeyCode::Esc);
    assert_eq!(
        selection(&app).as_deref(),
        Some(&["option 0".to_owned()][..]),
        "the question came back with its selection"
    );
}

#[test]
pub(super) fn a_panel_round_trip_keeps_the_replaced_draft_and_its_token() {
    for fullscreen in [false, true] {
        let (mut app, _sent, _home) = session_with_queue(false, &[]);
        app.fullscreen = fullscreen;
        app.composer.prepend_skill("/skill:review");
        typed(&mut app, "remote draft");
        let draft = app.composer.text().to_owned();
        assert_eq!(draft, "/skill:review remote draft");

        let ctrl_p = crate::ui::terminal::KeyEvent::new(KeyCode::Char('p'), Modifiers::CTRL);
        app.handle(InputEvent::Key(ctrl_p));
        typed(&mut app, "models");
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.prompt, Some(Prompt::Models(_))));

        press(&mut app, KeyCode::Esc);
        assert_eq!(app.composer.text(), "/models");
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.composer.text(), "/");
        press(&mut app, KeyCode::Esc);
        assert!(!app.composer.palette_open());
        assert_eq!(
            app.composer.text(),
            draft,
            "the last Esc restores the draft and its token"
        );
    }
}

#[test]
pub(super) fn closing_the_command_bar_over_a_question_restores_the_stashed_draft() {
    for fullscreen in [false, true] {
        let (mut app, _sent, _home) = asked();
        app.fullscreen = fullscreen;
        assert!(matches!(app.prompt, Some(Prompt::Ask(_))));
        app.composer.prepend_skill("/skill:review");
        typed(&mut app, "remote draft");
        let draft = app.composer.text().to_owned();
        assert_eq!(draft, "/skill:review remote draft");

        let ctrl_p = crate::ui::terminal::KeyEvent::new(KeyCode::Char('p'), Modifiers::CTRL);
        app.handle(InputEvent::Key(ctrl_p));
        assert!(app.palette_stash.is_some());
        assert_eq!(app.composer.text(), "/");

        press(&mut app, KeyCode::Esc);
        assert!(!app.composer.palette_open());
        assert_eq!(
            app.composer.text(),
            draft,
            "closing the command bar restores the draft and its token"
        );
        assert!(
            matches!(app.prompt, Some(Prompt::Ask(_))),
            "the question keeps the screen"
        );
        assert!(app.palette_stash.is_none());
    }
}

#[test]
pub(super) fn escape_from_an_async_update_returns_to_its_command_list() {
    for fullscreen in [false, true] {
        let (mut app, sent, _home) = session_with_queue(false, &[]);
        app.fullscreen = fullscreen;
        typed(&mut app, "keep");
        let ctrl_p = crate::ui::terminal::KeyEvent::new(KeyCode::Char('p'), Modifiers::CTRL);
        app.handle(InputEvent::Key(ctrl_p));
        typed(&mut app, "upd");
        press(&mut app, KeyCode::Enter);
        assert!(matches!(sent.borrow().last(), Some(Command::CheckUpdate)));
        assert!(app.prompt.is_none());

        app.apply(Update::UpgradeChecked(Ok(Some(update_offer()))));
        assert!(matches!(app.prompt, Some(Prompt::Upgrade(_))));
        press(&mut app, KeyCode::Esc);
        assert!(app.prompt.is_none());
        assert!(app.composer.palette_open());
        assert_eq!(app.composer.text(), "/upd");

        press(&mut app, KeyCode::Esc);
        assert_eq!(app.composer.text(), "/");
        press(&mut app, KeyCode::Esc);
        assert!(!app.composer.palette_open());
        assert_eq!(
            app.composer.text(),
            "keep",
            "the replaced draft comes back last"
        );

        app.handle(InputEvent::Key(ctrl_p));
        typed(&mut app, "upd");
        press(&mut app, KeyCode::Enter);
        app.apply(Update::UpgradeChecked(Ok(None)));
        assert_eq!(
            app.composer.text(),
            "keep",
            "an up-to-date check gives the draft back without a dialog"
        );
    }
}

#[test]
pub(super) fn a_draft_typed_while_an_update_check_waits_survives_the_offer() {
    for fullscreen in [false, true] {
        let (mut app, sent, _home) = session_with_queue(false, &[]);
        app.fullscreen = fullscreen;
        typed(&mut app, "old");
        let ctrl_p = crate::ui::terminal::KeyEvent::new(KeyCode::Char('p'), Modifiers::CTRL);
        app.handle(InputEvent::Key(ctrl_p));
        typed(&mut app, "upd");
        press(&mut app, KeyCode::Enter);
        assert!(matches!(sent.borrow().last(), Some(Command::CheckUpdate)));

        app.composer.prepend_skill("/skill:review");
        typed(&mut app, "new draft");
        let draft = app.composer.text().to_owned();

        app.apply(Update::UpgradeChecked(Ok(Some(update_offer()))));
        assert!(matches!(app.prompt, Some(Prompt::Upgrade(_))));
        press(&mut app, KeyCode::Esc);
        assert!(app.prompt.is_none());
        assert!(!app.composer.palette_open());
        assert_eq!(
            app.composer.text(),
            draft,
            "the draft and token typed while waiting stay put"
        );
    }
}

#[test]
pub(super) fn a_clipboard_attachment_during_an_update_check_is_kept() {
    for fullscreen in [false, true] {
        for offer_first in [false, true] {
            for delete in [false, true] {
                if offer_first && delete {
                    continue;
                }
                let (mut app, sent, _home) = session_with_queue(false, &[]);
                app.fullscreen = fullscreen;
                typed(&mut app, "old");
                let ctrl_p =
                    crate::ui::terminal::KeyEvent::new(KeyCode::Char('p'), Modifiers::CTRL);
                app.handle(InputEvent::Key(ctrl_p));
                typed(&mut app, "upd");
                press(&mut app, KeyCode::Enter);
                assert!(matches!(sent.borrow().last(), Some(Command::CheckUpdate)));

                let (send, receive) = std::sync::mpsc::channel();
                app.clipboard = Some(ClipboardRead::Native(receive));
                if offer_first {
                    app.apply(Update::UpgradeChecked(Ok(Some(update_offer()))));
                    assert!(matches!(app.prompt, Some(Prompt::Upgrade(_))));
                }
                send.send(Ok(crate::media::clipboard::Source::Text("attached".into())))
                    .unwrap();
                app.tick();
                assert_eq!(app.composer.text(), "attached");
                if delete {
                    for _ in 0.."attached".len() {
                        press(&mut app, KeyCode::Backspace);
                    }
                    assert!(app.composer.is_empty());
                }

                if !offer_first {
                    app.apply(Update::UpgradeChecked(Ok(Some(update_offer()))));
                    assert!(matches!(app.prompt, Some(Prompt::Upgrade(_))));
                }
                press(&mut app, KeyCode::Esc);
                assert!(app.prompt.is_none());
                assert!(!app.composer.palette_open());
                assert_eq!(
                    app.composer.text(),
                    if delete { "" } else { "attached" },
                    "the clipboard attachment survives; a deleted one does not reveal the old draft"
                );
            }
        }
    }
}

#[test]
pub(super) fn a_deleted_clipboard_attachment_does_not_reveal_the_old_draft() {
    for fullscreen in [false, true] {
        let (mut app, sent, _home) = session_with_queue(false, &[]);
        app.fullscreen = fullscreen;
        typed(&mut app, "old");
        let ctrl_p = crate::ui::terminal::KeyEvent::new(KeyCode::Char('p'), Modifiers::CTRL);
        app.handle(InputEvent::Key(ctrl_p));
        typed(&mut app, "upd");
        press(&mut app, KeyCode::Enter);
        assert!(matches!(sent.borrow().last(), Some(Command::CheckUpdate)));

        let (send, receive) = std::sync::mpsc::channel();
        app.clipboard = Some(ClipboardRead::Native(receive));
        send.send(Ok(crate::media::clipboard::Source::Text("attached".into())))
            .unwrap();
        app.tick();
        app.apply(Update::UpgradeChecked(Ok(None)));
        for _ in 0.."attached".len() {
            press(&mut app, KeyCode::Backspace);
        }
        assert!(app.composer.is_empty());
        assert!(
            !app.composer.palette_open(),
            "the old draft does not come back after the attachment is deleted"
        );
    }
}

#[test]
pub(super) fn a_failed_clipboard_read_during_an_update_check_keeps_the_old_draft() {
    for fullscreen in [false, true] {
        for offer in [false, true] {
            let (mut app, sent, _home) = session_with_queue(false, &[]);
            app.fullscreen = fullscreen;
            typed(&mut app, "old");
            let ctrl_p = crate::ui::terminal::KeyEvent::new(KeyCode::Char('p'), Modifiers::CTRL);
            app.handle(InputEvent::Key(ctrl_p));
            typed(&mut app, "upd");
            press(&mut app, KeyCode::Enter);
            assert!(matches!(sent.borrow().last(), Some(Command::CheckUpdate)));

            let (send, receive) = std::sync::mpsc::channel();
            app.clipboard = Some(ClipboardRead::Native(receive));
            if offer {
                app.apply(Update::UpgradeChecked(Ok(Some(update_offer()))));
                assert!(matches!(app.prompt, Some(Prompt::Upgrade(_))));
            } else {
                app.apply(Update::UpgradeChecked(Ok(None)));
            }
            send.send(Err("no clipboard".into())).unwrap();
            app.tick();
            if offer {
                press(&mut app, KeyCode::Esc);
            }
            assert!(app.prompt.is_none());
            assert!(!app.composer.palette_open());
            assert_eq!(
                app.composer.text(),
                "old",
                "a failed read leaves the replaced draft recoverable"
            );
        }
    }
}

#[test]
pub(super) fn an_old_update_result_does_not_clear_a_new_command_menu() {
    for fullscreen in [false, true] {
        let (mut app, sent, _home) = session_with_queue(false, &[]);
        app.fullscreen = fullscreen;
        typed(&mut app, "old");
        let ctrl_p = crate::ui::terminal::KeyEvent::new(KeyCode::Char('p'), Modifiers::CTRL);
        app.handle(InputEvent::Key(ctrl_p));
        typed(&mut app, "upd");
        press(&mut app, KeyCode::Enter);
        assert!(matches!(sent.borrow().last(), Some(Command::CheckUpdate)));

        typed(&mut app, "new");
        app.handle(InputEvent::Key(ctrl_p));
        assert!(app.composer.palette_open());
        app.apply(Update::UpgradeChecked(Ok(None)));
        assert!(app.composer.palette_open(), "the new menu stays open");

        press(&mut app, KeyCode::Esc);
        assert!(!app.composer.palette_open());
        assert_eq!(
            app.composer.text(),
            "new",
            "the old result does not replace the new menu's draft"
        );
    }
}

#[test]
pub(super) fn an_empty_command_bar_during_an_update_check_keeps_the_old_draft() {
    for fullscreen in [false, true] {
        for gesture in ["ctrl_p", "slash"] {
            for offer in [false, true] {
                let (mut app, sent, _home) = session_with_queue(false, &[]);
                app.fullscreen = fullscreen;
                app.composer.prepend_skill("/skill:review");
                typed(&mut app, "keep");
                let draft = app.composer.text().to_owned();
                let ctrl_p =
                    crate::ui::terminal::KeyEvent::new(KeyCode::Char('p'), Modifiers::CTRL);
                app.handle(InputEvent::Key(ctrl_p));
                typed(&mut app, "upd");
                press(&mut app, KeyCode::Enter);
                assert!(matches!(sent.borrow().last(), Some(Command::CheckUpdate)));

                if gesture == "ctrl_p" {
                    app.handle(InputEvent::Key(ctrl_p));
                } else {
                    typed(&mut app, "/");
                }
                assert!(app.composer.palette_open());
                press(&mut app, KeyCode::Esc);
                assert!(!app.composer.palette_open());
                assert_eq!(app.composer.text(), draft, "the saved draft returns");

                if offer {
                    app.apply(Update::UpgradeChecked(Ok(Some(update_offer()))));
                    assert!(matches!(app.prompt, Some(Prompt::Upgrade(_))));
                    press(&mut app, KeyCode::Esc);
                } else {
                    app.apply(Update::UpgradeChecked(Ok(None)));
                }
                assert_eq!(
                    app.composer.text(),
                    draft,
                    "the later result does not clear the restored draft"
                );
            }
        }
    }
}

#[test]
pub(super) fn escape_clears_the_command_filter_then_closes_at_the_root() {
    for fullscreen in [false, true] {
        let (mut app, sent, _home) = session_with_queue(false, &[]);
        app.fullscreen = fullscreen;
        typed(&mut app, "keep");
        let ctrl_p = crate::ui::terminal::KeyEvent::new(KeyCode::Char('p'), Modifiers::CTRL);
        app.handle(InputEvent::Key(ctrl_p));
        typed(&mut app, "mod");
        assert_eq!(app.composer.text(), "/mod");

        press(&mut app, KeyCode::Esc);
        assert_eq!(app.composer.text(), "/", "the filter is cleared");
        assert!(app.composer.palette_open(), "the command list stays open");

        press(&mut app, KeyCode::Esc);
        assert!(!app.composer.palette_open(), "the root closes the bar");
        assert_eq!(app.composer.text(), "keep", "the replaced draft returns");
        assert!(sent.borrow().is_empty(), "Esc sent nothing");
    }
}

#[test]
pub(super) fn escape_returns_from_a_panel_root_to_the_command_list() {
    for fullscreen in [false, true] {
        let (mut app, sent, _home) = session_with_queue(false, &[]);
        app.fullscreen = fullscreen;
        typed(&mut app, "/");
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.prompt, Some(Prompt::Models(_))));
        assert!(matches!(sent.borrow().last(), Some(Command::ListModels)));

        press(&mut app, KeyCode::Esc);
        assert!(app.prompt.is_none(), "the panel root closes at Esc");
        assert!(
            app.composer.palette_open(),
            "the command list stays open at the panel's root"
        );
        assert_eq!(app.composer.text(), "/", "the list query is restored");

        let before = sent.borrow().len();
        press(&mut app, KeyCode::Enter);
        assert!(
            matches!(app.prompt, Some(Prompt::Models(_))),
            "the selected row is restored"
        );
        assert_eq!(
            sent.borrow().len(),
            before + 1,
            "the restored row runs the command it names"
        );
    }
}

#[test]
pub(super) fn escape_steps_back_from_a_panel_child_to_its_root_before_the_list() {
    use crate::model::session::{ModelPolicyUpdate, SubagentModelPolicy};

    for fullscreen in [false, true] {
        let (mut app, _sent, _home) = session_with_queue(false, &[]);
        app.fullscreen = fullscreen;
        typed(&mut app, "/models");
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.prompt, Some(Prompt::Models(_))));
        app.apply(Update::ModelPolicy(ModelPolicyUpdate::Read {
            revision: "1".into(),
            policy: SubagentModelPolicy::Inherit,
            saved: false,
        }));

        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Esc);
        assert!(
            matches!(app.prompt, Some(Prompt::Models(_))),
            "the child page returns to the panel root"
        );
        assert!(
            !app.composer.palette_open(),
            "the command list does not open from the panel root's parent"
        );

        press(&mut app, KeyCode::Esc);
        assert!(app.prompt.is_none(), "the panel root closes at Esc");
        assert!(app.composer.palette_open());
        assert_eq!(app.composer.text(), "/models");
    }
}

pub(super) fn open_test_report(app: &mut App) -> u64 {
    press(app, KeyCode::Char('/'));
    typed(app, "report");
    press(app, KeyCode::Enter);
    match &app.prompt {
        Some(Prompt::Report(report)) => report.id,
        _ => panic!("expected report panel"),
    }
}

pub(super) fn prepared_report(
    report_id: &str,
    plan_id: &str,
) -> crate::projection::report::Prepared {
    serde_json::from_value(serde_json::json!({
        "reportId": report_id,
        "plan": {
            "planId": plan_id, "generation": {"kind": "local"},
            "evidence": {"timeline":{"recent":[],"truncated":false}}, "instructionsStatus": "none"
        }
    }))
    .unwrap()
}

#[test]
pub(super) fn report_targets_the_shown_session_during_a_run_and_keeps_the_home_fallback() {
    use crate::projection::report::{Action, Captured, Operation, Reply, Request, Target};

    for fullscreen in [false, true] {
        let (mut app, sent, _home) = asked();
        app.fullscreen = fullscreen;
        app.apply(Update::Switched {
            session_id: String::new(),
            kind: SwitchKind::Resumed,
            cwd: None,
        });
        app.run_command("report", "");
        assert_eq!(
            app.notice.as_ref().map(|(text, _)| text.as_str()),
            Some(t("No session to report."))
        );
        app.apply(Update::Reportable {
            error: Captured::observed(
                Operation::SessionRead,
                Some("session_closed"),
                "Could not read conversation state".into(),
            ),
            show_error: true,
        });
        let panel = open_test_report(&mut app);
        assert!(matches!(
            sent.borrow().last(),
            Some(Command::Report(Request {
                action: Action::Prepare(Target::Error(_)),
                ..
            }))
        ));
        let mut prepared = prepared_report("error", "p1");
        prepared.plan.evidence.timeline = None;
        prepared.plan.evidence.unavailable =
            Some(crate::projection::report::EvidenceUnavailable::NoReference);
        app.apply(Update::ReportReply {
            panel,
            reply: Reply::Prepared(None, prepared),
        });
        let Some(Prompt::Report(report)) = &app.prompt else {
            panic!("expected report panel")
        };
        let screen = report.render(110, 20, &app.palette).join("\n");
        assert!(screen.contains(t(
            "Includes app version, system info, provider errors, and recent activity when available. No chat text."
        )));
        assert!(!screen.contains(t("[ ] Include chat context"),));
        assert!(!screen.contains(t(
            "Review the ZIP before sharing; it may contain sensitive text."
        )));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert!(matches!(
            sent.borrow().last(),
            Some(Command::Report(Request { action: Action::Generate(draft), .. }))
                if draft.session.is_none() && draft.plan_id == "p1"
        ));
        app.apply(Update::ReportReply {
            panel,
            reply: Reply::Failed {
                message: "Generation cancelled".into(),
                draft_missing: false,
                draft_expired: false,
            },
        });
        press(&mut app, KeyCode::Esc);

        app.apply(Update::Switched {
            session_id: "s2".into(),
            kind: SwitchKind::Resumed,
            cwd: Some("/work".into()),
        });
        app.apply(Update::Snapshot(Box::new(ViewSnapshot {
            session_id: "s2".into(),
            running: true,
            ..ViewSnapshot::default()
        })));
        assert!(app.running());
        let panel = open_test_report(&mut app);
        assert!(
            matches!(sent.borrow().last(), Some(Command::Report(Request { action: Action::Prepare(Target::Session(session)), .. })) if session == "s2")
        );
        app.apply(Update::ReportReply {
            panel,
            reply: Reply::Prepared(Some("s2".into()), prepared_report("r2", "p1")),
        });
        let Some(Prompt::Report(report)) = &app.prompt else {
            panic!("expected report panel")
        };
        let screen = report.render(90, 20, &app.palette).join("\n");
        assert!(screen.contains(t("Create a session report")));
        assert!(screen.contains(t("Recent activity · no records to include")));
        // Redaction is always on in the collapsed view and is stated in
        // the summary instead of exposing a toggle.
        let flat: String = screen
            .split('\n')
            .flat_map(|line| {
                crate::ui::render::panel::strip_escapes(line)
                    .chars()
                    .filter(|c| *c != '│')
                    .collect::<Vec<_>>()
            })
            .filter(|c| !c.is_whitespace())
            .collect();
        let redacted: String = t(
            "Sensitive values are automatically redacted; the report is built on your computer and nothing is sent until you choose to share it.",
        )
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
        assert!(flat.contains(&redacted), "{screen}");
        for (width, budget) in [(110, 20), (36, 22)] {
            let screen = report.render(width, budget, &app.palette);
            assert!(screen.len() <= budget);
            assert!(
                screen
                    .iter()
                    .all(|line| { crate::ui::render::panel::visible_width(line) <= width })
            );
            let text: String = screen
                .iter()
                .flat_map(|line| {
                    crate::ui::render::panel::strip_escapes(line)
                        .chars()
                        .filter(|c| !c.is_whitespace() && *c != '│')
                        .collect::<Vec<_>>()
                })
                .collect();
            for notice in [
                "Includes app version, system info, and session diagnostics; recent activity is included when available.",
                "No chat text is included; without it the team may be unable to debug the bug.",
                "[ ] Include chat context",
                "Sensitive values are automatically redacted; the report is built on your computer and nothing is sent until you choose to share it.",
            ] {
                let notice: String = t(notice).chars().filter(|c| !c.is_whitespace()).collect();
                assert!(
                    text.contains(&notice),
                    "missing notice at {width}x{budget}: {text}"
                );
            }
        }
        let Some(Prompt::Report(report)) = &app.prompt else {
            panic!("expected report panel")
        };
        let compact = report.render(36, 8, &app.palette);
        assert!(compact.len() <= 8);
        assert!(
            compact
                .iter()
                .all(|line| { crate::ui::render::panel::visible_width(line) <= 36 })
        );
        assert!(compact.join("\n").contains(t("Save report ZIP locally")));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert!(matches!(
            sent.borrow().last(),
            Some(Command::Report(Request { action: Action::Generate(draft), .. }))
                if draft.plan_id == "p1"
        ));
        app.apply(Update::ReportReply {
            panel,
            reply: Reply::Failed {
                message: "Generation cancelled".into(),
                draft_missing: false,
                draft_expired: false,
            },
        });
        press(&mut app, KeyCode::Esc);

        app.apply(Update::Switched {
            session_id: String::new(),
            kind: SwitchKind::Resumed,
            cwd: None,
        });
        app.run_command("report", "");
        assert_eq!(
            app.notice.as_ref().map(|(text, _)| text.as_str()),
            Some(t("No session to report."))
        );
    }
}

#[test]
pub(super) fn report_stays_open_on_snapshot_and_restores_the_pending_answer_on_close() {
    use crate::projection::report::{Action, Reply, Request};

    for fullscreen in [false, true] {
        let (mut app, sent, _home) = asked();
        app.fullscreen = fullscreen;
        app.session_id = "s1".into();
        press(&mut app, KeyCode::Char(' '));
        let answer = selection(&app).expect("selected answer");
        let panel = open_test_report(&mut app);
        let mut snapshot = app.snapshot.clone().unwrap();
        snapshot.history_complete = true;
        app.apply(Update::Snapshot(Box::new(snapshot)));
        assert!(matches!(app.prompt, Some(Prompt::Report(_))));
        app.apply(Update::ReportReply {
            panel,
            reply: Reply::Prepared(Some("s1".into()), prepared_report("r1", "p1")),
        });
        press(&mut app, KeyCode::Esc);
        assert_eq!(selection(&app), Some(answer));
        assert!(matches!(
            sent.borrow().last(),
            Some(Command::Report(Request {
                action: Action::Cancel {
                    draft,
                    generation: false,
                },
                ..
            })) if draft.report_id == "r1"
        ));
    }
}

#[test]
pub(super) fn report_replans_after_a_failed_generate_and_preserves_options_after_expiry() {
    use crate::projection::report::{Action, Reply, Request, Target};

    let (mut app, sent, _home) = asked();
    app.session_id = "s1".into();
    let panel = open_test_report(&mut app);
    app.apply(Update::ReportReply {
        panel,
        reply: Reply::Prepared(Some("s1".into()), prepared_report("r1", "p1")),
    });
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(matches!(
        sent.borrow().last(),
        Some(Command::Report(Request {
            action: Action::Plan {
                redact: false,
                include_conversation: false,
                ..
            },
            ..
        }))
    ));
    let Some(Prompt::Report(report)) = &app.prompt else {
        panic!("expected report panel")
    };
    let notice = report.render(110, 20, &app.palette).join("\n");
    assert!(notice.contains(t("[ ] Not redacted — originals kept for evaluation")));
    assert!(notice.contains(t(
        "Redaction is off — originals are kept for evaluation; nothing is sent until you choose to share it."
    )));
    assert!(notice.contains(t(
        "Includes app version, system info, and session diagnostics; recent activity is included when available."
    )));
    assert!(notice.contains(t(
        "No chat text is included; without it the team may be unable to debug the bug."
    )));
    assert!(notice.contains(t("[ ] Include chat context"),));
    app.apply(Update::ReportReply {
        panel,
        reply: Reply::Plan(prepared_report("r1", "p2").plan),
    });
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Enter);
    assert!(matches!(
        sent.borrow().last(),
        Some(Command::Report(Request {
            action: Action::Plan {
                redact: false,
                include_conversation: true,
                ..
            },
            ..
        }))
    ));
    app.apply(Update::ReportReply {
        panel,
        reply: Reply::Plan(prepared_report("r1", "p2b").plan),
    });
    for _ in 0..6 {
        press(&mut app, KeyCode::Down);
    }
    app.apply(Update::ReportReply {
        panel,
        reply: Reply::Plan(prepared_report("r1", "p3").plan),
    });
    press(&mut app, KeyCode::Enter);
    assert!(matches!(
        sent.borrow().last(),
        Some(Command::Report(Request { action: Action::Generate(draft), .. }))
            if draft.plan_id == "p3"
    ));
    app.apply(Update::ReportReply {
        panel,
        reply: Reply::Failed {
            message: "Generation cancelled".into(),
            draft_missing: false,
            draft_expired: false,
        },
    });
    press(&mut app, KeyCode::Enter);
    assert!(matches!(
        sent.borrow().last(),
        Some(Command::Report(Request {
            action: Action::Plan { draft, redact: false, include_conversation: true, .. },
            ..
        })) if draft.report_id == "r1"
    ));
    app.apply(Update::ReportReply {
        panel,
        reply: Reply::Failed {
            message: "Report not found".into(),
            draft_missing: true,
            draft_expired: true,
        },
    });
    let Some(Prompt::Report(report)) = &app.prompt else {
        panic!("expected report panel")
    };
    let screen = report.render(110, 30, &app.palette).join("\n");
    assert!(
        screen.contains(t("The report preview expired. Prepare it again.")),
        "{screen}"
    );
    assert!(screen.contains("Report not found"), "{screen}");
    let Some(Prompt::Report(report)) = &app.prompt else {
        panic!("expected report panel")
    };
    assert!(
        report
            .render(110, 30, &app.palette)
            .join("\n")
            .contains(t("Prepare report again")),
        "plan-less state promises a refresh, not a ZIP"
    );
    app.apply(Update::Switched {
        session_id: "s2".into(),
        kind: SwitchKind::Resumed,
        cwd: Some("/work".into()),
    });
    press(&mut app, KeyCode::Enter);
    assert!(matches!(
        sent.borrow().last(),
        Some(Command::Report(Request { action: Action::Prepare(Target::Session(session)), .. }))
            if session == "s1"
    ));
    app.apply(Update::ReportReply {
        panel,
        reply: Reply::Prepared(Some("s1".into()), prepared_report("r2", "p4")),
    });
    assert!(matches!(
        sent.borrow().last(),
        Some(Command::Report(Request {
            action: Action::Plan { draft, redact: false, include_conversation: true, .. },
            ..
        })) if draft.report_id == "r2"
            && draft.session.as_deref() == Some("s1")
    ));
}

#[test]
pub(super) fn report_omit_toggles_send_directives_and_update_the_preview() {
    use crate::projection::report::{Action, Reply, Request};

    let (mut app, sent, _home) = asked();
    app.session_id = "s1".into();
    let panel = open_test_report(&mut app);
    app.apply(Update::ReportReply {
        panel,
        reply: Reply::Prepared(Some("s1".into()), prepared_report("r1", "p1")),
    });
    let plan_assert = |sent: &std::rc::Rc<std::cell::RefCell<Vec<Command>>>, expected: &str| {
        assert!(matches!(
            sent.borrow().last(),
            Some(Command::Report(Request {
                action: Action::Plan { instructions, .. },
                ..
            })) if instructions == expected
        ));
    };
    // Expand extra options, then toggle OmitTimeline: focus walks
    // Conversation -> MoreOptions -> (expanded) -> OmitTimeline.
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    plan_assert(&sent, "omit timeline");
    app.apply(Update::ReportReply {
        panel,
        reply: Reply::Plan(prepared_report("r1", "p2").plan),
    });
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    plan_assert(&sent, "omit timeline, omit error codes");
    app.apply(Update::ReportReply {
        panel,
        reply: Reply::Plan(prepared_report("r1", "p3").plan),
    });
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    plan_assert(
        &sent,
        "omit timeline, omit error codes, omit correlation ids",
    );
    let mut plan = prepared_report("r1", "p4").plan;
    plan.evidence.timeline = None;
    plan.evidence.unavailable = Some(crate::projection::report::EvidenceUnavailable::Omitted);
    app.apply(Update::ReportReply {
        panel,
        reply: Reply::Plan(plan),
    });
    let Some(Prompt::Report(report)) = &app.prompt else {
        panic!("expected report panel")
    };
    assert!(
        report
            .render(110, 20, &app.palette)
            .join("\n")
            .contains(t("Recent activity · not included in the report"))
    );
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Enter);
    plan_assert(&sent, "omit timeline, omit correlation ids");
}

#[test]
pub(super) fn report_first_prepare_failure_keeps_its_reason_without_calling_it_expired() {
    use crate::projection::report::Reply;

    let (mut app, _sent, _home) = asked();
    app.session_id = "s1".into();
    let panel = open_test_report(&mut app);
    app.apply(Update::ReportReply {
        panel,
        reply: Reply::Failed {
            message: "Session is unavailable".into(),
            draft_missing: true,
            draft_expired: false,
        },
    });
    let Some(Prompt::Report(report)) = &app.prompt else {
        panic!("expected report panel")
    };
    let screen = report.render(110, 30, &app.palette).join("\n");
    assert!(
        !screen.contains(t("The report preview expired. Prepare it again.")),
        "{screen}"
    );
    assert!(screen.contains("Session is unavailable"), "{screen}");
}

#[test]
pub(super) fn report_failure_with_a_draft_keeps_the_error_without_calling_it_expired() {
    use crate::projection::report::Reply;

    let (mut app, _sent, _home) = asked();
    app.session_id = "s1".into();
    let panel = open_test_report(&mut app);
    app.apply(Update::ReportReply {
        panel,
        reply: Reply::Prepared(Some("s1".into()), prepared_report("r1", "p1")),
    });
    app.apply(Update::ReportReply {
        panel,
        reply: Reply::Failed {
            message: "Session closed".into(),
            draft_missing: true,
            draft_expired: false,
        },
    });
    let Some(Prompt::Report(report)) = &app.prompt else {
        panic!("expected report panel")
    };
    let screen = report.render(110, 30, &app.palette).join("\n");
    assert!(
        !screen.contains(t("The report preview expired. Prepare it again.")),
        "{screen}"
    );
    assert!(screen.contains("Session closed"), "{screen}");
}

#[test]
pub(super) fn space_toggles_the_focused_report_choice() {
    use crate::projection::report::{Action, Reply, Request};

    let (mut app, sent, _home) = asked();
    app.session_id = "s1".into();
    let panel = open_test_report(&mut app);
    app.apply(Update::ReportReply {
        panel,
        reply: Reply::Prepared(Some("s1".into()), prepared_report("r1", "p1")),
    });
    let Some(Prompt::Report(report)) = &app.prompt else {
        panic!("expected report panel")
    };
    let screen = report.render(110, 20, &app.palette).join("\n");
    assert!(screen.contains(t(
        "PgUp/PgDn details · ↑↓ move · Enter/Space select · Esc close"
    )));
    // Conversation is the first row: Space toggles it on.
    press(&mut app, KeyCode::Char(' '));
    assert!(matches!(
        sent.borrow().last(),
        Some(Command::Report(Request {
            action: Action::Plan {
                include_conversation: true,
                ..
            },
            ..
        }))
    ));
    app.apply(Update::ReportReply {
        panel,
        reply: Reply::Plan(prepared_report("r1", "p2").plan),
    });
    // At 32 columns both actions stay visible, in English and Chinese.
    {
        let Some(Prompt::Report(report)) = &app.prompt else {
            panic!("expected report panel")
        };
        // Both action rows must be complete at 32 columns (not just a
        // recognizable prefix), in English and Chinese.
        let narrow = report.render(32, 34, &app.palette).join("\n");
        assert!(narrow.contains(t("Save report ZIP locally")), "{narrow}");
        assert!(narrow.contains(t("Save ZIP + email draft")), "{narrow}");
        crate::ui::i18n::set(crate::locale::Locale::ZhCn);
        let narrow_zh = report.render(32, 34, &app.palette).join("\n");
        crate::ui::i18n::set(crate::locale::Locale::En);
        assert!(narrow_zh.contains("生成报告并保存到本地"), "{narrow_zh}");
        assert!(narrow_zh.contains("保存 ZIP 并打开邮件草稿"), "{narrow_zh}");
        // One longer translation must also stay complete (de).
        crate::ui::i18n::set(crate::locale::Locale::De);
        let narrow_de = report.render(32, 34, &app.palette).join("\n");
        crate::ui::i18n::set(crate::locale::Locale::En);
        assert!(narrow_de.contains("ZIP lokal speichern"), "{narrow_de}");
        assert!(narrow_de.contains("ZIP speichern + Entwurf"), "{narrow_de}");
    }
    press(&mut app, KeyCode::Char(' '));
    assert!(matches!(
        sent.borrow().last(),
        Some(Command::Report(Request {
            action: Action::Plan {
                include_conversation: false,
                ..
            },
            ..
        }))
    ));
}

#[test]
pub(super) fn report_result_preview_scrubs_escapes_and_pages_both_files() {
    use crate::projection::report::{GeneratedReport, Reply, ReportFiles};
    use base64::{Engine, engine::general_purpose::STANDARD};

    for fullscreen in [false, true] {
        let (mut app, _sent, _home) = asked();
        app.fullscreen = fullscreen;
        app.session_id = "s1".into();
        let panel = open_test_report(&mut app);
        let mut prepared = prepared_report("r1", "p1");
        prepared.plan.files = Some(ReportFiles {
            report: "report line\n".repeat(60) + "last-report\x1b]52;terminal\x07",
            diagnostics: "diagnostic line\n".repeat(60) + "last-diagnostic",
        });
        app.apply(Update::ReportReply {
            panel,
            reply: Reply::Prepared(Some("s1".into()), prepared),
        });
        // Generate and save: the result panel carries the preview.
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        let generated: GeneratedReport = serde_json::from_value(serde_json::json!({
            "title": "Test report",
            "files": {
                "report.md": "report line\n".repeat(60) + "last-report\x1b]52;terminal\x07",
                "diagnostics.json": "diagnostic line\n".repeat(60) + "last-diagnostic"
            },
            "archive": {"base64": STANDARD.encode(b"PK\x03\x04fixture")},
            "sharing": {
                "githubIssueUrl": "https://github.com/arcships/dim/issues/new",
                "discordUrl": "https://discord.gg/example",
                "description": "Test report"
            }
        }))
        .unwrap();
        app.apply(Update::ReportReply {
            panel,
            reply: Reply::Generated(generated),
        });
        let screen = |app: &App| {
            let Some(Prompt::Report(report)) = &app.prompt else {
                panic!("expected result")
            };
            crate::ui::render::panel::strip_escapes(&report.render(100, 8, &app.palette).join("\n"))
        };
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert!(screen(&app).contains("--- report.md ---"));
        assert!(!screen(&app).contains("last-diagnostic"));
        let mut both = String::new();
        for _ in 0..25 {
            both.push_str(&screen(&app));
            press(&mut app, KeyCode::PageDown);
        }
        assert!(both.contains("last-report\\u{1b}]52;terminal\\u{7}"));
        assert!(both.contains("--- diagnostics.json ---"));
        assert!(both.contains("last-diagnostic"));
        press(&mut app, KeyCode::Esc);
    }
}

#[test]
pub(super) fn report_conversation_opt_in_replaces_preview_and_hides_it_again_when_unchecked() {
    use crate::projection::report::{Action, Reply, ReportFiles, Request};

    for fullscreen in [false, true] {
        let (mut app, sent, _home) = asked();
        app.fullscreen = fullscreen;
        app.session_id = "s1".into();
        let panel = open_test_report(&mut app);
        let mut prepared = prepared_report("r1", "p1");
        prepared.plan.files = Some(ReportFiles {
            report: "diagnostics-only-marker".into(),
            diagnostics: "{}".into(),
        });
        app.apply(Update::ReportReply {
            panel,
            reply: Reply::Prepared(Some("s1".into()), prepared),
        });
        let render = |app: &App, width, height| {
            let Some(Prompt::Report(report)) = &app.prompt else {
                panic!("expected report panel")
            };
            let rows = report.render(width, height, &app.palette);
            assert!(rows.len() <= height);
            assert!(
                rows.iter()
                    .all(|line| crate::ui::render::panel::visible_width(line) <= width)
            );
            rows.join("\n")
        };
        // Conversation is the first row: Enter toggles it on directly.
        press(&mut app, KeyCode::Enter);
        assert!(matches!(
            sent.borrow().last(),
            Some(Command::Report(Request {
                action: Action::Plan {
                    redact: true,
                    include_conversation: true,
                    ..
                },
                ..
            }))
        ));
        assert!(!render(&app, 90, 20).contains("diagnostics-only-marker"));
        let mut plan = prepared_report("r1", "p2").plan;
        plan.evidence.conversation = serde_json::from_value(serde_json::json!([{}])).unwrap();
        plan.files = Some(ReportFiles {
            report: "redacted-excerpt-marker".into(),
            diagnostics: "{}".into(),
        });
        app.apply(Update::ReportReply {
            panel,
            reply: Reply::Plan(plan),
        });
        let screen = render(&app, 90, 20);
        assert!(screen.contains(t("[x] Include chat context (redacted)"),));
        assert!(
            screen.contains(t(
                "Includes recent chat messages. Obvious secrets are removed; review before sharing."
            )),
            "SCREEN:\n{screen}"
        );
        assert!(screen.contains("redacted-excerpt-marker"));
        press(&mut app, KeyCode::Enter);
        assert!(matches!(
            sent.borrow().last(),
            Some(Command::Report(Request {
                action: Action::Plan {
                    redact: true,
                    include_conversation: false,
                    ..
                },
                ..
            }))
        ));
        app.apply(Update::ReportReply {
            panel,
            reply: Reply::Plan(prepared_report("r1", "p1").plan),
        });
        app.apply(Update::ReportReply {
            panel,
            reply: Reply::Plan({
                let mut plan = prepared_report("r1", "p1").plan;
                plan.files = Some(ReportFiles {
                    report: "diagnostics-only-marker".into(),
                    diagnostics: "{}".into(),
                });
                plan
            }),
        });
        let screen = render(&app, 90, 20);
        assert!(screen.contains(t("[ ] Include chat context"),));
        let flat: String = screen
            .split('\n')
            .flat_map(|line| {
                crate::ui::render::panel::strip_escapes(line)
                    .chars()
                    .filter(|c| *c != '│')
                    .collect::<Vec<_>>()
            })
            .filter(|c| !c.is_whitespace())
            .collect();
        let includes: String = t(
            "Includes app version, system info, and session diagnostics; recent activity is included when available.",
        )
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
        assert!(
            flat.contains(&includes),
            "FLAT:\n{flat}\nINCLUDES:\n{includes}\nSCREEN:\n{screen}"
        );
        let narrow: String = render(&app, 32, 24)
            .split('\n')
            .flat_map(|line| {
                crate::ui::render::panel::strip_escapes(line)
                    .chars()
                    .filter(|c| *c != '│')
                    .collect::<Vec<_>>()
            })
            .filter(|c| !c.is_whitespace())
            .collect();
        let consequence: String =
            t("No chat text is included; without it the team may be unable to debug the bug.")
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect();
        assert!(narrow.contains(&consequence), "{narrow}");
        assert!(!screen.contains("redacted-excerpt-marker"));
    }
}

#[test]
pub(super) fn report_email_saves_exact_bytes_and_keeps_scope_out_of_public_sharing() {
    use crate::projection::report::{GeneratedReport, Reply};
    use base64::{Engine, engine::general_purpose::STANDARD};
    use sha2::{Digest, Sha256};

    let archive = concat!(
        "UEsDBBQAAAAAAAAAIQBDv6ajAgAAAAIAAAAQAAAAZGlhZ25vc3RpY3MuanNvbnt9",
        "UEsDBBQAAAAAAAAAIQAdZACtFQAAABUAAAAJAAAAcmVwb3J0Lm1kc2VjcmV0LXNlc3Npb24tbWFya2Vy",
        "UEsBAhQDFAAAAAAAAAAhAEO/pqMCAAAAAgAAABAAAAAAAAAAAAAAAIABAAAAAGRpYWdub3N0aWNzLmpzb24",
        "QSwECFAMUAAAAAAAAACEAHWQArRUAAAAVAAAACQAAAAAAAAAAAAAAgAEwAAAAcmVwb3J0Lm1kUEsFBgAAAAACAAIAdQAAAGwAAAAAAA==",
    );
    let bytes = STANDARD.decode(archive).unwrap();
    let digest = format!("{:x}", Sha256::digest(&bytes));
    for fullscreen in [false, true] {
        for outcome in [
            "match", "mismatch", "stale", "close", "cancel", "failure", "old",
        ] {
            let (mut app, sent, home) = asked();
            app.fullscreen = fullscreen;
            app.session_id = "s1".into();
            app.cwd_key = home.path().display().to_string();
            let panel = open_test_report(&mut app);
            let files =
                serde_json::json!({"report.md":"secret-session-marker", "diagnostics.json":"{}"});
            let mut prepared = prepared_report("r1", "p1");
            let planned = if outcome != "mismatch" {
                files.clone()
            } else {
                serde_json::json!({"report.md":"different", "diagnostics.json":"{}"})
            };
            prepared.plan.files =
                (outcome != "old").then(|| serde_json::from_value(planned).unwrap());
            app.apply(Update::ReportReply {
                panel,
                reply: Reply::Prepared(Some("s1".into()), prepared),
            });
            let Some(Prompt::Report(report)) = &app.prompt else {
                panic!("expected panel")
            };
            let screen = report.render(100, 26, &app.palette).join("\n");
            assert!(screen.contains(t("Save ZIP + email draft")));
            if outcome == "match" {
                assert!(
                    screen.contains("report.md: secret-session-marker")
                        && screen.contains("diagnostics.json: {}")
                );
            }
            let before = sent.borrow().len();
            for _ in 0..3 {
                press(&mut app, KeyCode::Down);
            }
            press(&mut app, KeyCode::Enter);
            assert_eq!(sent.borrow().len(), before + 1);
            assert!(
                matches!(sent.borrow().last(),Some(Command::Report(crate::projection::report::Request {action:crate::projection::report::Action::Generate(draft),..})) if draft.plan_id == "p1")
            );
            press(&mut app, KeyCode::Enter);
            assert_eq!(sent.borrow().len(), before + 1);
            assert!(matches!(app.prompt, Some(Prompt::Report(_))));
            let generated: GeneratedReport = serde_json::from_value(serde_json::json!({
                "title":"private-subject-marker", "files": files,
                "archive":{"base64":archive},
                "sharing":{"githubIssueUrl":"https://github.com/arcships/dim/issues/new?title=Diagnostic", "discordUrl":"https://discord.gg/ds35K3TadP", "description":"Diagnostic"}
            })).unwrap();
            if outcome == "cancel" {
                press(&mut app, KeyCode::Esc);
                // Cancelling drops both intents: the late matching
                // reply writes nothing and opens no draft.
                assert!(matches!(
                    sent.borrow().last(),
                    Some(Command::Report(crate::projection::report::Request {
                        action: crate::projection::report::Action::Cancel {
                            generation: true,
                            ..
                        },
                        ..
                    }))
                ));
            }
            if outcome == "close" {
                for _ in 0..4 {
                    press(&mut app, KeyCode::Down);
                }
                press(&mut app, KeyCode::Enter);
                assert!(!matches!(app.prompt, Some(Prompt::Report(_))));
            }
            if outcome == "failure" {
                app.report_reply(
                    panel,
                    Reply::Failed {
                        message: "offline".into(),
                        draft_missing: false,
                        draft_expired: false,
                    },
                    |_| panic!("failed generation opened mail"),
                );
            }
            let mut mail = String::new();
            app.report_reply(
                if outcome == "stale" { panel + 1 } else { panel },
                Reply::Generated(generated),
                |uri| {
                    mail = uri.to_owned();
                    false
                },
            );
            if outcome != "match" {
                assert!(mail.is_empty(), "{outcome}");
                assert_eq!(
                    std::fs::read_dir(home.path()).unwrap().count(),
                    0,
                    "{outcome}"
                );
                if outcome == "mismatch" {
                    let Some(Prompt::Report(report)) = &app.prompt else {
                        panic!("expected result")
                    };
                    let screen = report.render(110, 20, &app.palette).join("\n");
                    assert!(screen.contains(t(
                        "Email unavailable without matching plan and ZIP previews."
                    )));
                    assert!(!screen.contains(t("Open email draft")));
                    assert!(!screen.contains(t("Email details")));
                    std::fs::remove_dir(home.path()).unwrap();
                    press(&mut app, KeyCode::Enter);
                    assert!(!home.path().exists(), "{outcome}");
                    let Some(Prompt::Report(report)) = &app.prompt else {
                        panic!("expected result")
                    };
                    let screen = report.render(110, 20, &app.palette).join("\n");
                    assert!(screen.contains(t("Could not save ZIP")), "{screen}");
                    assert!(screen.contains(t(
                        "Email unavailable without matching plan and ZIP previews."
                    )));
                    assert!(mail.is_empty(), "{outcome}");
                    std::fs::create_dir(home.path()).unwrap();
                    press(&mut app, KeyCode::Enter);
                    assert_eq!(
                        std::fs::read_dir(home.path()).unwrap().count(),
                        1,
                        "{outcome}"
                    );
                    assert!(mail.is_empty(), "{outcome}");
                    let Some(Prompt::Report(report)) = &app.prompt else {
                        panic!("expected result")
                    };
                    let screen = report.render(110, 20, &app.palette).join("\n");
                    assert!(!screen.contains(t("Could not save ZIP")), "{screen}");
                    assert!(screen.contains(t(
                        "Email unavailable without matching plan and ZIP previews."
                    )));
                }
                if outcome == "old" {
                    let Some(Prompt::Report(report)) = &app.prompt else {
                        panic!("expected result")
                    };
                    let screen = report.render(110, 20, &app.palette).join("\n");
                    assert!(screen.contains(t(
                        "No plan preview was generated; the email draft needs a matching preview."
                    )));
                }
                continue;
            }
            let Some(Prompt::Report(report)) = &mut app.prompt else {
                panic!("expected report")
            };
            let enter = || crate::ui::terminal::KeyEvent::new(KeyCode::Enter, Modifiers::NONE);
            let path = report.saved_path().unwrap();
            assert_eq!(std::fs::read(path).unwrap(), bytes);
            assert!(mail.starts_with("mailto:feedback@arcships.ai?subject=Dim%20report&body="));
            assert!(mail.contains(&format!("%0D%0ASHA-256%3A%20{digest}")));
            assert!(mail.contains("no%20regression-testing%20authorization"));
            for forbidden in [
                "secret-session-marker",
                "private-subject-marker",
                "dim-report-",
                "+",
            ] {
                assert!(!mail.contains(forbidden), "{mail}");
            }
            let manual = report.render(160, 20, &app.palette).join("\n");
            assert!(manual.contains(t(
                "Could not launch email. Compose manually and attach the saved ZIP."
            )));
            assert!(manual.contains(&path.display().to_string()));
            assert!(manual.contains(&digest));
            assert!(manual.contains("feedback@arcships.ai"));
            report.key_with_opener(enter(), home.path(), |_| {
                panic!("returning from details must not reopen mail")
            });
            for _ in 0..4 {
                press(&mut app, KeyCode::Down);
            }
            let Some(Prompt::Report(report)) = &mut app.prompt else {
                panic!("expected report")
            };
            let mut public = String::new();
            report.key_with_opener(enter(), home.path(), |uri| {
                public = uri.to_owned();
                false
            });
            assert_eq!(
                public,
                "https://github.com/arcships/dim/issues/new?title=Diagnostic"
            );
        }
    }
}

#[test]
pub(super) fn report_cancel_drops_pending_intents_and_allows_the_control_write() {
    use crate::projection::report::{Action, GeneratedReport, Reply, ReportFiles};
    use base64::{Engine, engine::general_purpose::STANDARD};

    let archive = STANDARD.encode(b"PK\x03\x04fixture");
    for fullscreen in [false, true] {
        for (intent, cancelled) in [
            ("save", true),
            ("save", false),
            ("email", true),
            ("email", false),
        ] {
            let (mut app, sent, home) = asked();
            app.fullscreen = fullscreen;
            app.session_id = "s1".into();
            app.cwd_key = home.path().display().to_string();
            let panel = open_test_report(&mut app);
            let mut prepared = prepared_report("r1", "p1");
            prepared.plan.files = Some(ReportFiles {
                report: "reviewed".into(),
                diagnostics: "{}".into(),
            });
            app.apply(Update::ReportReply {
                panel,
                reply: Reply::Prepared(Some("s1".into()), prepared),
            });
            // Expand the advanced area, then walk to the action row:
            // Conversation -> More options -> (expanded) -> the action.
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Enter);
            let downs = if intent == "save" { 5 } else { 6 };
            for _ in 0..downs {
                press(&mut app, KeyCode::Down);
            }
            press(&mut app, KeyCode::Enter);
            assert!(matches!(
                sent.borrow().last(),
                Some(Command::Report(crate::projection::report::Request {
                    action: Action::Generate(..),
                    ..
                }))
            ));
            if cancelled {
                press(&mut app, KeyCode::Esc);
                assert!(matches!(
                    sent.borrow().last(),
                    Some(Command::Report(crate::projection::report::Request {
                        action: Action::Cancel {
                            generation: true,
                            ..
                        },
                        ..
                    }))
                ));
                // The crash path: navigate while the focus sits past the
                // folded, shorter control list, before any reply arrives.
                for _ in 0..3 {
                    press(&mut app, KeyCode::Down);
                }
                press(&mut app, KeyCode::Tab);
            }
            // A late matching reply: only the uncancelled control path
            // writes the ZIP (and the email path opens the draft).
            let generated: GeneratedReport = serde_json::from_value(serde_json::json!({
                "title": "Test report",
                "files": {"report.md": "reviewed", "diagnostics.json": "{}"},
                "archive": {"base64": archive},
                "sharing": {
                    "githubIssueUrl": "https://github.com/arcships/dim/issues/new",
                    "discordUrl": "https://discord.gg/example",
                    "description": "Test report"
                }
            }))
            .unwrap();
            let mut mail = String::new();
            app.report_reply(panel, Reply::Generated(generated), |uri| {
                mail = uri.to_owned();
                false
            });
            let written = std::fs::read_dir(home.path()).unwrap().count();
            if cancelled {
                assert_eq!(
                    written, 0,
                    "{intent}: a cancelled intent must not write the ZIP"
                );
                assert!(
                    mail.is_empty(),
                    "{intent}: a cancelled intent must not open mail"
                );
            } else if intent == "save" {
                assert_eq!(written, 1, "{intent}: the control path saves the ZIP once");
                assert!(mail.is_empty(), "{intent}");
            } else {
                assert_eq!(
                    written, 1,
                    "{intent}: the control path saves before the draft"
                );
                assert!(
                    mail.starts_with("mailto:feedback@arcships.ai"),
                    "{intent}: {mail}"
                );
            }
        }
    }
}
