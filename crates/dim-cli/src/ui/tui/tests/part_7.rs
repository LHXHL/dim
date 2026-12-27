use super::*;

#[test]
pub(super) fn report_result_email_reuses_zip_after_preview_save_or_save_retry() {
    use crate::projection::report::{Archive, GeneratedReport, Reply, ReportFiles, Sharing};
    use base64::{Engine, engine::general_purpose::STANDARD};
    use sha2::{Digest, Sha256};

    let bytes = b"PK\x03\x04fixture";
    let digest = format!("{:x}", Sha256::digest(bytes));
    for fullscreen in [false, true] {
        for retry in [false, true] {
            let (mut app, _sent, home) = asked();
            app.fullscreen = fullscreen;
            app.session_id = "s1".into();
            let workspace = home.path().join("report-workspace");
            if !retry {
                std::fs::create_dir(&workspace).unwrap();
            }
            app.cwd_key = workspace.display().to_string();
            let panel = open_test_report(&mut app);
            let files = || ReportFiles {
                report: "reviewed diagnostic".into(),
                diagnostics: "{}".into(),
            };
            let mut prepared = prepared_report("r1", "p1");
            prepared.plan.files = Some(files());
            app.apply(Update::ReportReply {
                panel,
                reply: Reply::Prepared(Some("s1".into()), prepared),
            });
            for _ in 0..if retry { 3 } else { 2 } {
                press(&mut app, KeyCode::Down);
            }
            press(&mut app, KeyCode::Enter);
            app.report_reply(
                panel,
                Reply::Generated(GeneratedReport {
                    title: "Test report".into(),
                    files: Some(files()),
                    archive: Archive {
                        base64: STANDARD.encode(bytes),
                    },
                    sharing: Sharing {
                        github_issue_url: String::new(),
                        discord_url: String::new(),
                        description: String::new(),
                    },
                }),
                |_| panic!("mail must not launch on Generate or on a failed save"),
            );
            let render = |app: &App, width, height| {
                let Some(Prompt::Report(report)) = &app.prompt else {
                    panic!("expected result")
                };
                report.render(width, height, &app.palette).join("\n")
            };
            if retry {
                assert!(render(&app, 100, 16).contains(t("Could not save ZIP")));
                std::fs::create_dir(&workspace).unwrap();
            }
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Enter);
            assert!(render(&app, 64, 8).contains("reviewed diagnostic"));
            press(&mut app, KeyCode::Esc);
            press(&mut app, KeyCode::Up);
            press(&mut app, KeyCode::Enter);
            let path = std::fs::read_dir(&workspace)
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Down);
            assert!(render(&app, 32, 6).contains(t("Open email draft")));
            let enter = || crate::ui::terminal::KeyEvent::new(KeyCode::Enter, Modifiers::NONE);
            let Some(Prompt::Report(report)) = &mut app.prompt else {
                panic!("expected result")
            };
            let mut opened = false;
            report.key_with_opener(enter(), &workspace, |uri| {
                opened = true;
                assert!(uri.contains(&format!("%0D%0ASHA-256%3A%20{digest}")));
                assert!(!uri.contains("reviewed"));
                false
            });
            assert!(opened);
            assert_eq!(report.saved_path(), Some(path.as_path()));
            assert_eq!(std::fs::read_dir(&workspace).unwrap().count(), 1);
            assert!(render(&app, 140, 14).contains(t(
                "Could not launch email. Compose manually and attach the saved ZIP."
            )));
            press(&mut app, KeyCode::Esc);
            press(&mut app, KeyCode::Down);
            assert!(render(&app, 32, 6).contains(t("Email details")));
            let Some(Prompt::Report(report)) = &mut app.prompt else {
                panic!("expected result")
            };
            report.key_with_opener(enter(), &workspace, |_| {
                panic!("manual details must not open mail")
            });
            let details = render(&app, 160, 14);
            assert!(details.contains(&path.display().to_string()));
            assert!(details.contains(&digest));
            press(&mut app, KeyCode::Esc);
            std::fs::write(&path, b"changed archive").unwrap();
            press(&mut app, KeyCode::Up);
            let Some(Prompt::Report(report)) = &mut app.prompt else {
                panic!("expected result")
            };
            report.key_with_opener(enter(), &workspace, |_| {
                panic!("changed ZIP must not open mail")
            });
            let screen = render(&app, 140, 14);
            assert!(screen.contains(t(
                "Saved ZIP missing, unreadable, or changed. Save a new copy."
            )));
            assert!(!screen.contains(&digest));
            assert_eq!(std::fs::read_dir(&workspace).unwrap().count(), 1);

            press(&mut app, KeyCode::Enter);
            let Some(Prompt::Report(report)) = &app.prompt else {
                panic!("expected result")
            };
            let copy = report.saved_path().unwrap().to_owned();
            assert_ne!(copy, path);
            assert_eq!(std::fs::read(&copy).unwrap(), bytes);
            assert_eq!(std::fs::read(&path).unwrap(), b"changed archive");
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Down);
            let Some(Prompt::Report(report)) = &mut app.prompt else {
                panic!("expected result")
            };
            let mut launched = false;
            report.key_with_opener(enter(), &workspace, |uri| {
                launched = true;
                assert!(uri.contains(&format!("%0D%0ASHA-256%3A%20{digest}")));
                true
            });
            assert!(launched);
            press(&mut app, KeyCode::Esc);
            press(&mut app, KeyCode::Down);
            let Some(Prompt::Report(report)) = &mut app.prompt else {
                panic!("expected result")
            };
            report.key_with_opener(enter(), &workspace, |_| panic!("manual details"));
            let details = render(&app, 160, 14);
            assert!(details.contains(&copy.display().to_string()));
            assert!(details.contains(&digest));
        }
    }
}

#[test]
pub(super) fn report_close_before_save_never_activates_a_share_destination() {
    use crate::projection::report::{Archive, GeneratedReport, Reply, Sharing};
    use base64::{Engine, engine::general_purpose::STANDARD};

    for fullscreen in [false, true] {
        let (mut app, _sent, home) = asked();
        app.fullscreen = fullscreen;
        app.session_id = "s1".into();
        app.cwd_key = home.path().display().to_string();
        let panel = open_test_report(&mut app);
        app.apply(Update::ReportReply {
            panel,
            reply: Reply::Generated(GeneratedReport {
                title: "Test report".into(),
                files: None,
                archive: Archive {
                    base64: STANDARD.encode(b"PK\x03\x04fixture"),
                },
                sharing: Sharing {
                    github_issue_url: "https://github.com/arcships/dim/issues/new".into(),
                    discord_url: "https://discord.gg/ds35K3TadP".into(),
                    description: "Diagnostic summary".into(),
                },
            }),
        });
        let Some(Prompt::Report(report)) = &app.prompt else {
            panic!("expected report panel")
        };
        let screen = report.render(90, 20, &app.palette).join("\n");
        assert!(!screen.contains(t("Draft a GitHub issue")));
        assert!(!screen.contains(t("Give feedback on Discord")));
        assert!(!screen.contains("feedback@arcships.ai"));
        assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Enter);
        assert!(!matches!(app.prompt, Some(Prompt::Report(_))));
        assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
    }
}

#[test]
pub(super) fn report_saves_only_bounded_zip_bytes_after_disconnect() {
    use crate::projection::report::{Archive, GeneratedReport, Reply, Sharing};
    use base64::{Engine, engine::general_purpose::STANDARD};

    let valid = b"PK\x03\x04fixture".to_vec();
    let mut oversized = valid.clone();
    oversized.resize(64 * 1024 + 1, 0);
    for (bytes, should_save) in [
        (b"invalid".to_vec(), false),
        (oversized, false),
        (valid, true),
    ] {
        let (mut app, _sent, home) = asked();
        app.session_id = "s1".into();
        app.cwd_key = home.path().display().to_string();
        let panel = open_test_report(&mut app);
        app.apply(Update::ReportReply {
            panel,
            reply: Reply::Generated(GeneratedReport {
                title: "Test report".into(),
                files: None,
                archive: Archive {
                    base64: STANDARD.encode(&bytes),
                },
                sharing: Sharing {
                    github_issue_url: "https://github.com/another/repo/issues/new".into(),
                    discord_url: String::new(),
                    description: String::new(),
                },
            }),
        });
        app.apply(Update::Failed("Disconnected".into()));
        let Some(Prompt::Report(report)) = &app.prompt else {
            panic!("expected report panel");
        };
        assert!(
            !report
                .render(90, 20, &app.palette)
                .join("\n")
                .contains("feedback@arcships.ai")
        );
        press(&mut app, KeyCode::Enter);
        let Some(Prompt::Report(report)) = &app.prompt else {
            panic!("expected report panel");
        };
        assert_eq!(report.saved_path().is_some(), should_save);
        let screen = report.render(36, 20, &app.palette).join("\n");
        assert!(!screen.contains(t("Open email draft")));
        assert_eq!(screen.contains(t("Draft a GitHub issue")), should_save);
        assert_eq!(screen.contains(t("Give feedback on Discord")), should_save);
        if !should_save {
            press(&mut app, KeyCode::Tab);
            press(&mut app, KeyCode::Enter);
            assert!(
                !matches!(app.prompt, Some(Prompt::Report(_))),
                "after a failed save, the second action is Close, not Share"
            );
            assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
            continue;
        }
        if let Some(path) = report.saved_path() {
            assert_eq!(path.parent(), Some(home.path()));
            assert!(
                path.file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .starts_with("dim-report-")
            );
            assert_eq!(
                path.extension().and_then(std::ffi::OsStr::to_str),
                Some("zip")
            );
            assert_eq!(std::fs::read(path).unwrap(), bytes);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(
                    std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
                    0o600
                );
            }
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Enter);
            let Some(Prompt::Report(report)) = &app.prompt else {
                panic!("expected report panel");
            };
            assert!(
                report
                    .render(90, 20, &app.palette)
                    .join("\n")
                    .contains(t("Could not open the share destination"))
            );
        } else {
            assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
        }
    }
}

#[test]
pub(super) fn a_question_dropped_under_a_panel_stays_gone() {
    let (mut app, _sent, _home) = asked();
    press(&mut app, KeyCode::Char('/'));
    typed(&mut app, "models");
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.prompt, Some(Prompt::Models(_))));

    app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        projection_id: 7,
        focus: "main".into(),
        ..ViewSnapshot::default()
    })));
    assert!(
        matches!(app.prompt, Some(Prompt::Models(_))),
        "the panel stays open"
    );
    press(&mut app, KeyCode::Esc);
    assert!(app.prompt.is_none(), "the question is gone for good");
}

#[test]
pub(super) fn a_question_dropped_under_the_palette_leaves_the_palette() {
    let (mut app, sent, _home) = asked();
    press(&mut app, KeyCode::Char('/'));
    typed(&mut app, "mc");
    app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        projection_id: 7,
        focus: "main".into(),
        ..ViewSnapshot::default()
    })));
    assert!(app.prompt.is_none());
    assert_eq!(app.composer.text(), "/mc", "the query stays");
    press(&mut app, KeyCode::Enter);
    assert!(
        matches!(
            sent.borrow().last(),
            Some(Command::Management(ManagementRequest {
                area: Area::Mcp,
                action: ManagementAction::List,
            }))
        ),
        "the palette opened the MCP panel"
    );
}

#[test]
pub(super) fn the_free_text_answer_takes_slash_only_once_it_edits() {
    let (mut app, sent, _home) = asked();
    for _ in 0..6 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Char('/'));
    assert!(
        app.composer.palette_open(),
        "`/` opens the palette on the row"
    );
    assert!(
        matches!(&app.prompt, Some(Prompt::Ask(prompt)) if !prompt.typing),
        "it did not start the answer"
    );
    press(&mut app, KeyCode::Esc);
    assert!(!app.composer.palette_open());

    press(&mut app, KeyCode::Enter);
    assert!(matches!(&app.prompt, Some(Prompt::Ask(prompt)) if prompt.typing));
    typed(&mut app, "/usr/local");
    match &app.prompt {
        Some(Prompt::Ask(prompt)) => assert_eq!(prompt.draft.text(), "/usr/local"),
        _ => panic!("the answer is being edited"),
    }
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Enter);
    match sent.borrow().last() {
        Some(Command::AskAnswers { answers, .. }) => assert_eq!(
            answers[0].custom.as_deref(),
            Some("/usr/local"),
            "/ inside the answer is text"
        ),
        _ => panic!("the answer carries the path"),
    }
}

#[test]
pub(super) fn settings_recording_sends_its_words() {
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
    app.run_command("settings", "recording on");
    assert!(matches!(sent.borrow().last(), Some(Command::Recording(words)) if words == "on"));
    app.run_command("settings", "recording");
    assert!(matches!(sent.borrow().last(), Some(Command::Recording(words)) if words.is_empty()));
}

pub(super) fn image_app(work: &std::path::Path) -> (App, tempfile::TempDir) {
    let home = tempfile::tempdir().unwrap();
    let theme = test_theme();
    let app = App::new(
        Box::new(Idle),
        MarkdownRenderer::new(&theme),
        theme.palette.clone(),
        home.path().to_path_buf(),
        work.to_str().unwrap().into(),
    );
    (app, home)
}

pub(super) fn wide_png(path: &std::path::Path, width: u32) {
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(width, 2)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    std::fs::write(path, png.into_inner()).unwrap();
}

#[test]
pub(super) fn a_pasted_image_path_inserts_its_token_after_the_read() {
    use dim_agent_capabilities::file_storage::images::MAX_EDGE;
    let width = MAX_EDGE * 2;
    let work = tempfile::tempdir().unwrap();
    let image = work.path().join("wide.png");
    wide_png(&image, width);
    let (mut app, _home) = image_app(work.path());
    app.handle(InputEvent::Paste(image.display().to_string()));
    assert_eq!(app.composer.text(), "");
    assert_eq!(
        app.notice.as_ref().map(|(text, _)| text.as_str()),
        Some("Reading image…")
    );
    assert!(app.image_read.is_some());
    let deadline = Instant::now() + std::time::Duration::from_secs(30);
    while app.image_read.is_some() {
        assert!(Instant::now() < deadline, "the read did not return");
        app.tick();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(
        app.composer.display_text(),
        format!("[Image #1 · {width}×2 → {MAX_EDGE}×1]")
    );
    assert!(app.notice.is_none());
}

#[test]
pub(super) fn a_paste_during_an_image_read_is_refused() {
    let work = tempfile::tempdir().unwrap();
    let image = work.path().join("wide.png");
    wide_png(&image, 4096);
    let (mut app, _home) = image_app(work.path());
    let (send, receive) = std::sync::mpsc::channel();
    app.image_read = Some(ImageRead {
        plan: Vec::new(),
        receive,
    });
    app.handle(InputEvent::Paste(image.display().to_string()));
    assert_eq!(
        app.notice.as_ref().map(|(text, _)| text.as_str()),
        Some("An image is still being inserted; paste again when it is in")
    );
    assert_eq!(app.composer.text(), "");
    drop(send);
}

#[test]
pub(super) fn a_reader_thread_that_dies_fails_the_read() {
    let work = tempfile::tempdir().unwrap();
    let image = work.path().join("wide.png");
    wide_png(&image, 4096);
    let (mut app, _home) = image_app(work.path());
    let (send, receive) = std::sync::mpsc::channel();
    drop(send);
    app.image_read = Some(ImageRead {
        plan: Vec::new(),
        receive,
    });
    app.tick();
    assert!(app.image_read.is_none());
    assert_eq!(
        app.notice.as_ref().map(|(text, _)| text.as_str()),
        Some("The image could not be read")
    );
    assert_eq!(app.composer.text(), "");
    app.handle(InputEvent::Paste(image.display().to_string()));
    assert!(
        app.image_read.is_some(),
        "the next paste starts its own read"
    );
}

#[test]
pub(super) fn a_clipboard_paste_during_an_image_read_is_refused() {
    let work = tempfile::tempdir().unwrap();
    let (mut app, _home) = image_app(work.path());
    let (send, receive) = std::sync::mpsc::channel();
    app.image_read = Some(ImageRead {
        plan: Vec::new(),
        receive,
    });
    let _ = app.handle(InputEvent::Key(crate::ui::terminal::KeyEvent::new(
        KeyCode::Char('v'),
        Modifiers::CTRL,
    )));
    assert_eq!(
        app.notice.as_ref().map(|(text, _)| text.as_str()),
        Some("An image is still being inserted; paste again when it is in")
    );
    assert!(app.clipboard.is_none());
    drop(send);
}

#[test]
pub(super) fn a_paste_during_a_clipboard_read_is_refused() {
    let work = tempfile::tempdir().unwrap();
    let image = work.path().join("wide.png");
    wide_png(&image, 4096);
    let (mut app, _home) = image_app(work.path());
    let (send, receive) = std::sync::mpsc::channel();
    app.clipboard = Some(ClipboardRead::Native(receive));
    app.handle(InputEvent::Paste(image.display().to_string()));
    assert_eq!(
        app.notice.as_ref().map(|(text, _)| text.as_str()),
        Some("The clipboard is still being inserted; paste again when it is in")
    );
    assert_eq!(app.composer.text(), "");
    assert!(app.image_read.is_none());
    drop(send);
}

#[test]
pub(super) fn a_save_reply_without_its_panel_still_settles_the_draft() {
    use crate::model::session::{ManagementReply, ManagementView};
    pub(super) fn view() -> ManagementView {
        ManagementView::default()
    }
    pub(super) fn save_reply(result: ManagementResult) -> Update {
        Update::Management(ManagementReply {
            request: ManagementRequest {
                area: Area::Hooks,
                action: ManagementAction::Save {
                    id: None,
                    source: None,
                    expected_revision: "user:1".into(),
                    document: serde_json::json!({}),
                },
            },
            result,
        })
    }
    let root = tempfile::tempdir().unwrap();
    let theme = test_theme();
    let mut app = App::new(
        Box::new(Idle),
        MarkdownRenderer::new(&theme),
        theme.palette.clone(),
        root.path().join("home"),
        "/w".into(),
    );
    let draft = |app: &mut App| {
        app.hold_draft(ManagementDraft {
            area: Area::Hooks,
            target: WriteTarget::Area {
                revision: "user:1".into(),
            },
            draft: editor::Draft::open(root.path(), Area::Hooks, "{}").unwrap(),
            seed: None,
        });
        app.management_edits
            .last()
            .unwrap()
            .draft
            .path()
            .to_path_buf()
    };
    let path = draft(&mut app);
    app.apply(save_reply(ManagementResult::View {
        view: Box::new(view()),
        note: None,
    }));
    assert!(!path.exists(), "the written draft is removed");
    assert_eq!(
        app.notice.as_ref().map(|(text, _)| text.as_str()),
        Some("Saved.")
    );
    assert!(app.management_edits.is_empty());
    let path = draft(&mut app);
    app.apply(save_reply(ManagementResult::Applied {
        note: None,
        read_error: "catalog unavailable".into(),
    }));
    assert!(!path.exists(), "an applied write keeps no draft");
    let (text, _) = app.notice.clone().unwrap();
    assert_eq!(text, "Saved. catalog unavailable");
    assert!(!text.contains("kept in"), "{text}");
    assert!(app.management_edits.is_empty());
    app.management_edits.push(ManagementDraft {
        area: Area::Scheduled,
        target: WriteTarget::Create,
        draft: editor::Draft::open(root.path(), Area::Scheduled, "{}").unwrap(),
        seed: None,
    });
    let path = app
        .management_edits
        .last()
        .unwrap()
        .draft
        .path()
        .to_path_buf();
    app.apply(Update::Management(ManagementReply {
        request: ManagementRequest {
            area: Area::Scheduled,
            action: ManagementAction::Add {
                document: serde_json::json!({}),
            },
        },
        result: ManagementResult::View {
            view: Box::new(view()),
            note: Some("Added digest.".into()),
        },
    }));
    assert!(!path.exists(), "the created draft is removed");
    assert_eq!(
        app.notice.as_ref().map(|(text, _)| text.as_str()),
        Some("Added digest.")
    );
    app.apply(Update::Management(ManagementReply {
        request: ManagementRequest {
            area: Area::Scheduled,
            action: ManagementAction::Run {
                id: "job-1".into(),
                source: None,
                document: None,
                seed: None,
            },
        },
        result: ManagementResult::View {
            view: Box::new(view()),
            note: Some("Run job-1: skipped (overlap).".into()),
        },
    }));
    assert_eq!(
        app.notice.as_ref().map(|(text, _)| text.as_str()),
        Some("Run job-1: skipped (overlap).")
    );
    let path = draft(&mut app);
    app.apply(save_reply(ManagementResult::Refused(
        ManagementRefusal::Refused("nope".into()),
    )));
    assert!(path.exists(), "the refused draft stays");
    let (text, _) = app.notice.clone().unwrap();
    assert!(text.contains("nope"), "{text}");
    assert!(text.contains(&path.display().to_string()), "{text}");
    let kept = app.management_edits.first().expect("the link stays");
    assert_eq!(
        kept.target,
        WriteTarget::Area {
            revision: "user:1".into()
        }
    );
    assert_eq!(kept.draft.path(), path.as_path());
    let path = draft(&mut app);
    app.apply(save_reply(ManagementResult::Refused(
        ManagementRefusal::Conflict {
            message: "The user document changed since it was read.".into(),
            view: Ok(Box::new(view())),
        },
    )));
    assert!(path.exists(), "the conflicted draft stays");
    let (text, _) = app.notice.clone().unwrap();
    assert!(text.contains("The user document changed"), "{text}");
    assert!(text.contains(&path.display().to_string()), "{text}");
    assert!(app.management_edits.is_empty(), "a conflict drops the link");
}

#[test]
pub(super) fn a_toggle_without_its_panel_names_the_entrys_label() {
    use crate::model::session::{
        ActionKind, ManagementEntry, ManagementGroup, ManagementReply, ManagementView, RemoveVerb,
    };
    let root = tempfile::tempdir().unwrap();
    let theme = test_theme();
    let mut app = App::new(
        Box::new(Idle),
        MarkdownRenderer::new(&theme),
        theme.palette.clone(),
        root.path().join("home"),
        "/w".into(),
    );
    let mut panel = ManagementPanel::new(Area::Skills, None);
    panel.set_result(&ManagementReply {
        request: ManagementRequest {
            area: Area::Skills,
            action: ManagementAction::List,
        },
        result: ManagementResult::View {
            view: Box::new(ManagementView {
                groups: vec![ManagementGroup {
                    heading: "user".into(),
                    entries: vec![ManagementEntry {
                        id: "user:commit".into(),
                        source: None,
                        label: "commit".into(),
                        detail: Vec::new(),
                        enabled: Some(true),
                        states: Vec::new(),
                        actions: vec![ActionKind::Toggle],
                        remove_verb: RemoveVerb::Remove,
                        document: None,
                        run: None,
                    }],
                }],
                ..ManagementView::default()
            }),
            note: None,
        },
    });
    app.prompt = Some(Prompt::Management(Box::new(panel)));
    let request = ManagementRequest {
        area: Area::Skills,
        action: ManagementAction::Toggle {
            id: "user:commit".into(),
            source: None,
            enabled: false,
        },
    };
    app.remember_named(&request);
    app.prompt = None;
    app.apply(Update::Management(ManagementReply {
        request,
        result: ManagementResult::Applied {
            note: None,
            read_error: "catalog unavailable".into(),
        },
    }));
    let (text, _) = app.notice.clone().unwrap();
    assert_eq!(text, "Disabled commit. catalog unavailable");
}

#[test]
pub(super) fn a_reply_for_another_providers_models_leaves_the_panel_as_it_is() {
    use crate::model::session::{
        ActionKind, ManagementEntry, ManagementGroup, ManagementReply, ManagementView, RemoveVerb,
    };
    let root = tempfile::tempdir().unwrap();
    let theme = test_theme();
    let mut app = App::new(
        Box::new(Idle),
        MarkdownRenderer::new(&theme),
        theme.palette.clone(),
        root.path().join("home"),
        "/w".into(),
    );
    let row = |id: &str, label: &str| ManagementEntry {
        id: id.into(),
        source: None,
        label: label.into(),
        detail: Vec::new(),
        enabled: Some(true),
        states: Vec::new(),
        actions: vec![ActionKind::Toggle],
        remove_verb: RemoveVerb::Remove,
        document: None,
        run: None,
    };
    let area = Area::Models {
        provider_id: "a".into(),
    };
    let mut panel = ManagementPanel::new(area.clone(), None);
    panel.set_result(&ManagementReply {
        request: ManagementRequest {
            area: area.clone(),
            action: ManagementAction::List,
        },
        result: ManagementResult::View {
            view: Box::new(ManagementView {
                groups: vec![ManagementGroup {
                    heading: "catalog".into(),
                    entries: vec![row("flash", "Flash")],
                }],
                ..ManagementView::default()
            }),
            note: None,
        },
    });
    app.prompt = Some(Prompt::Management(Box::new(panel)));
    app.apply(Update::Management(ManagementReply {
        request: ManagementRequest {
            area: Area::Models {
                provider_id: "b".into(),
            },
            action: ManagementAction::Toggle {
                id: "other".into(),
                source: None,
                enabled: false,
            },
        },
        result: ManagementResult::View {
            view: Box::new(ManagementView {
                groups: vec![ManagementGroup {
                    heading: "catalog".into(),
                    entries: vec![row("other", "Other")],
                }],
                ..ManagementView::default()
            }),
            note: Some("Disabled other.".into()),
        },
    }));
    let shown = match &app.prompt {
        Some(Prompt::Management(panel)) => panel.render(80, 20, &theme.palette).join(" "),
        _ => panic!("the panel for the first Provider stays open"),
    };
    assert!(shown.contains("Flash"), "{shown}");
    assert!(!shown.contains("Other"), "{shown}");
    let (text, _) = app.notice.clone().unwrap();
    assert_eq!(text, "Disabled other.");
}

#[test]
pub(super) fn a_closed_panel_run_keeps_the_owners_answer_on_one_line() {
    use crate::model::session::{ManagementReply, ManagementView};
    let root = tempfile::tempdir().unwrap();
    let theme = test_theme();
    let mut app = App::new(
        Box::new(Idle),
        MarkdownRenderer::new(&theme),
        theme.palette.clone(),
        root.path().join("home"),
        "/w".into(),
    );
    app.apply(Update::Management(ManagementReply {
        request: ManagementRequest {
            area: Area::Scheduled,
            action: ManagementAction::Run {
                id: "job-1".into(),
                source: None,
                document: None,
                seed: None,
            },
        },
        result: ManagementResult::View {
            view: Box::new(ManagementView::default()),
            note: Some("Run daily\u{1b}[31m: skipped\n(overlap).".into()),
        },
    }));
    let (text, _) = app.notice.clone().unwrap();
    assert_eq!(text, "Run daily: skipped (overlap).");
    assert!(
        !text.contains('\u{1b}') && !text.contains('\n') && !text.contains('\r'),
        "{text:?}"
    );
}

#[test]
pub(super) fn another_areas_panel_keeps_its_own_message() {
    use crate::model::session::ManagementReply;
    let root = tempfile::tempdir().unwrap();
    let theme = test_theme();
    let mut app = App::new(
        Box::new(Idle),
        MarkdownRenderer::new(&theme),
        theme.palette.clone(),
        root.path().join("home"),
        "/w".into(),
    );
    app.hold_draft(ManagementDraft {
        area: Area::Scheduled,
        target: WriteTarget::Create,
        draft: editor::Draft::open(root.path(), Area::Scheduled, "{}").unwrap(),
        seed: None,
    });
    let path = app
        .management_edits
        .last()
        .unwrap()
        .draft
        .path()
        .display()
        .to_string();
    app.prompt = Some(Prompt::Management(Box::new(ManagementPanel::new(
        Area::Skills,
        None,
    ))));
    app.apply(Update::Management(ManagementReply {
        request: ManagementRequest {
            area: Area::Scheduled,
            action: ManagementAction::Add {
                document: serde_json::Value::Null,
            },
        },
        result: ManagementResult::Refused(ManagementRefusal::Refused("nope".into())),
    }));
    let shown = match &app.prompt {
        Some(Prompt::Management(panel)) => panel.render(80, 20, &theme.palette).join(" "),
        _ => panic!("the Skills panel stays open"),
    };
    assert!(!shown.contains("nope"), "{shown}");
    assert!(!shown.contains(&path), "{shown}");
    assert!(!shown.contains("Your text is kept in"), "{shown}");
    let (text, _) = app.notice.clone().unwrap();
    assert!(text.contains("nope"), "{text}");
    assert!(text.contains(&path), "{text}");
    assert!(app.management_edits.first().unwrap().draft.path().exists());
}

#[test]
pub(super) fn a_create_reply_keeps_the_draft_and_its_link() {
    use crate::model::session::{ManagementReply, ManagementView};
    pub(super) fn create_reply(result: ManagementResult) -> Update {
        Update::Management(ManagementReply {
            request: ManagementRequest {
                area: Area::Scheduled,
                action: ManagementAction::Add {
                    document: serde_json::json!({}),
                },
            },
            result,
        })
    }
    pub(super) fn refused() -> ManagementResult {
        ManagementResult::Refused(ManagementRefusal::Refused("nope".into()))
    }
    pub(super) fn conflict() -> ManagementResult {
        ManagementResult::Refused(ManagementRefusal::Conflict {
            message: "The jobs changed since they were read.".into(),
            view: Ok(Box::new(ManagementView::default())),
        })
    }
    let root = tempfile::tempdir().unwrap();
    let theme = test_theme();
    let mut app = App::new(
        Box::new(Idle),
        MarkdownRenderer::new(&theme),
        theme.palette.clone(),
        root.path().join("home"),
        "/w".into(),
    );
    let draft = |app: &mut App| {
        app.hold_draft(ManagementDraft {
            area: Area::Scheduled,
            target: WriteTarget::Create,
            draft: editor::Draft::open(root.path(), Area::Scheduled, "{}").unwrap(),
            seed: None,
        });
        app.management_edits
            .last()
            .unwrap()
            .draft
            .path()
            .to_path_buf()
    };
    for result in [refused(), conflict()] {
        let path = draft(&mut app);
        app.apply(create_reply(result));
        assert!(path.exists(), "a create keeps its file: {path:?}");
        let kept = app.management_edits.first().expect("the link stays");
        assert_eq!(kept.draft.path(), path.as_path());
    }
    for result in [refused(), conflict()] {
        app.prompt = Some(Prompt::Management(Box::new(ManagementPanel::new(
            Area::Scheduled,
            None,
        ))));
        let path = draft(&mut app);
        app.apply(create_reply(result));
        assert!(path.exists(), "a create keeps its file: {path:?}");
        let kept = app.management_edits.first().expect("the link stays");
        assert_eq!(kept.draft.path(), path.as_path());
    }
}

#[cfg(unix)]
#[test]
pub(super) fn a_run_draft_is_sent_with_the_run_and_reopened_only_by_its_own_kind() {
    use crate::model::session::{ManagementReply, ManagementView};
    use std::os::unix::process::ExitStatusExt;
    pub(super) fn run_reply(result: ManagementResult) -> Update {
        Update::Management(ManagementReply {
            request: ManagementRequest {
                area: Area::Skills,
                action: ManagementAction::Run {
                    id: "job-1".into(),
                    source: None,
                    document: Some(serde_json::json!({"target": "edited"})),
                    seed: Some(serde_json::json!({"target": "src"})),
                },
            },
            result,
        })
    }
    let root = tempfile::tempdir().unwrap();
    let theme = test_theme();
    let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let mut app = App::new(
        Box::new(Recorder(sent.clone())),
        MarkdownRenderer::new(&theme),
        theme.palette.clone(),
        root.path().join("home"),
        "/w".into(),
    );
    let draft =
        || editor::Draft::open(root.path(), Area::Skills, "{\"target\":\"edited\"}").unwrap();
    let written = |app: &mut App, draft: editor::Draft| {
        let path = draft.path().to_path_buf();
        app.prompt = Some(Prompt::Management(Box::new(ManagementPanel::new(
            Area::Skills,
            None,
        ))));
        app.write_draft(
            ManagementDraft {
                area: Area::Skills,
                target: WriteTarget::Run {
                    id: "job-1".into(),
                    source: None,
                },
                draft,
                seed: Some(serde_json::json!({"target": "src"})),
            },
            false,
            "vi".into(),
            Ok(std::process::ExitStatus::from_raw(0)),
        );
        path
    };
    let path = written(&mut app, draft());
    assert!(matches!(
        sent.borrow().last(),
        Some(Command::Management(ManagementRequest {
            area: Area::Skills,
            action: ManagementAction::Run {
                id,
                source,
                document: Some(document),
                seed: Some(seed),
            },
        })) if id == "job-1"
            && *document == serde_json::json!({"target": "edited"})
            && *seed == serde_json::json!({"target": "src"})
    ));
    app.apply(run_reply(ManagementResult::View {
        view: Box::new(ManagementView::default()),
        note: None,
    }));
    assert!(!path.exists(), "a written run removes its draft");
    assert!(app.management_edits.is_empty());
    let path = written(&mut app, draft());
    app.apply(run_reply(ManagementResult::Refused(
        ManagementRefusal::Refused("nope".into()),
    )));
    assert!(path.exists(), "a refused run keeps its draft");
    let text = match &app.prompt {
        Some(Prompt::Management(panel)) => panel.render(100, 20, &app.palette).join(" "),
        _ => panic!("the panel stays open"),
    };
    assert!(text.contains("nope"), "{text}");
    assert!(text.contains("Your text is kept in"), "{text}");
    assert!(
        app.kept_draft(
            &Area::Skills,
            &WriteTarget::Entry {
                id: "job-1".into(),
                source: None,
                revision: "1".into(),
            },
        )
        .is_none(),
        "an edit never reopens a run's draft"
    );
    let (target, kept, seed) = app
        .kept_draft(
            &Area::Skills,
            &WriteTarget::Run {
                id: "job-1".into(),
                source: None,
            },
        )
        .expect("the run key reopens the draft");
    assert_eq!(
        target,
        WriteTarget::Run {
            id: "job-1".into(),
            source: None,
        }
    );
    assert_eq!(
        seed,
        Some(serde_json::json!({"target": "src"})),
        "the kept draft keeps the seed it was opened with, not the edited text"
    );
    assert_eq!(kept.path(), path.as_path());
}

#[test]
pub(super) fn an_inherited_compaction_card_shows_its_loaded_body() {
    use crate::model::view::CompactionDetailState;
    for fullscreen in [false, true] {
        let commands = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut drawn = Drawn::new((100, 32), None, true);
        drawn.app.host = Box::new(Recorder(commands.clone()));
        drawn.app.fullscreen = fullscreen;
        let mut projection = crate::projection::Projection::for_branch("main");
        let event = serde_json::from_value(serde_json::json!({"id":"compact-7","sequence":7,"create_at":1,"type":"display","name":"compaction","data":{"strategy":"summary"}})).unwrap();
        projection.apply("main", &event);
        let mut snapshot = projection.snapshot();
        snapshot.session_id = "source".into();
        snapshot.focus = "child".into();
        snapshot.default_branch_id = "child".into();
        snapshot.history_complete = true;
        std::sync::Arc::make_mut(&mut snapshot.rows[0]).branch_id = Some("main".into());
        drawn
            .app
            .apply(Update::Snapshot(Box::new(snapshot.clone())));
        drawn.draw();
        let block = drawn.app.dropped
            + drawn
                .app
                .history
                .iter()
                .position(|block| matches!(block, Block::Compaction { .. }))
                .unwrap();
        assert!(drawn.app.click(Some(block), 1, 100));
        assert!(matches!(
            commands.borrow().last(),
            Some(Command::CompactionDetails { targets, .. })
                if targets.len() == 1 && targets.first().unwrap().branch_id == "main"
        ));
        let mut loaded = snapshot.clone();
        std::sync::Arc::make_mut(&mut loaded.rows[0])
            .compaction
            .as_mut()
            .unwrap()
            .text = "Inherited compaction body".into();
        std::sync::Arc::make_mut(&mut loaded.rows[0])
            .compaction
            .as_mut()
            .unwrap()
            .detail
            .as_mut()
            .unwrap()
            .state = CompactionDetailState::Loaded;
        drawn.app.apply(Update::Snapshot(Box::new(loaded)));
        drawn.draw();
        assert!(
            drawn_text(&mut drawn).contains("Inherited compaction body"),
            "the inherited card shows its body"
        );
    }
}

#[test]
pub(super) fn compaction_disclosure_shares_body_releases_it_and_keeps_attachment_identity() {
    use crate::model::view::CompactionDetailState;
    for fullscreen in [false, true] {
        let commands = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut drawn = Drawn::new((100, 32), None, true);
        drawn.app.host = Box::new(Recorder(commands.clone()));
        drawn.app.fullscreen = fullscreen;
        drawn.app.tool_detail = Detail::Collapsed;
        let mut projection = crate::projection::Projection::default();
        let event = serde_json::from_value(serde_json::json!({"id":"compact-7","sequence":7,"create_at":1,"type":"display","name":"compaction","data":{"strategy":"summary"}})).unwrap();
        projection.apply("main", &event);
        let mut snapshot = projection.snapshot();
        snapshot.session_id = "source".into();
        snapshot.focus = "main".into();
        snapshot.history_complete = true;
        drawn
            .app
            .apply(Update::Snapshot(Box::new(snapshot.clone())));
        drawn.draw();
        assert!(commands.borrow().iter().all(|command| {
            !matches!(
                command,
                Command::CompactionDetails { targets, .. } if !targets.is_empty()
            )
        }));
        let block = drawn.app.dropped
            + drawn
                .app
                .history
                .iter()
                .position(|block| matches!(block, Block::Compaction { .. }))
                .unwrap();
        assert!(drawn.app.click(Some(block), 1, 100));
        assert!(
            matches!(commands.borrow().last(), Some(Command::CompactionDetails { targets, .. }) if targets.len() == 1 && targets.first().unwrap().session_id == "source")
        );
        let body: std::sync::Arc<str> = "Loaded compaction body".into();
        let weak = std::sync::Arc::downgrade(&body);
        let mut loaded = snapshot.clone();
        let view = std::sync::Arc::make_mut(&mut loaded.rows[0])
            .compaction
            .as_mut()
            .unwrap();
        view.text = body.clone();
        view.detail.as_mut().unwrap().state = CompactionDetailState::Loaded;
        drawn.app.apply(Update::Snapshot(Box::new(loaded)));
        drawn.draw();
        assert!(drawn_text(&mut drawn).contains("Loaded compaction body"));
        assert!(drawn.app.history.iter().any(|block| {
            matches!(
                block,
                Block::Compaction { text, .. } if std::sync::Arc::ptr_eq(text, &body)
            )
        }));
        drop(body);
        if fullscreen {
            drawn.app.set_fullscreen(false);
        } else {
            assert!(drawn.app.click(Some(block), 1, 100));
        }
        assert!(matches!(
            commands.borrow().last(),
            Some(Command::CompactionDetails { targets, .. }) if targets.is_empty()
        ));
        drawn
            .app
            .apply(Update::Snapshot(Box::new(snapshot.clone())));
        drawn.draw();
        assert!(
            weak.upgrade().is_none(),
            "closed detail has no retained shared body"
        );
        assert!(drawn.app.click(Some(block), 1, 100));
        drawn.app.switch_session("fork".into(), SwitchKind::Resumed);
        snapshot.session_id = "fork".into();
        snapshot.projection_id = 1;
        drawn.app.apply(Update::Snapshot(Box::new(snapshot)));
        drawn.draw();
        drawn.app.toggle_tool_details();
        drawn.app.toggle_tool_details();
        assert!(
            matches!(commands.borrow().last(), Some(Command::CompactionDetails { projection_id: 1, targets }) if targets.len() == 1 && targets.first().unwrap().session_id == "fork")
        );
        drawn.app.tool_detail = Detail::Collapsed;
        let mut task = background_task("member-task", "Member");
        task.kind = crate::model::view::TaskKind::Member(
            crate::model::view::MemberTarget::Session("member".into()),
        );
        let mut main = drawn.app.snapshot.as_ref().unwrap().clone();
        main.tasks.push(task.clone());
        drawn.app.apply(Update::Snapshot(Box::new(main.clone())));
        let mut panel = TasksPanel::new(&main, None);
        panel.open_card(task);
        panel.member(
            "member",
            Box::new(projection.snapshot()),
            crate::model::view::MemberConversationState::Live,
            None,
            None,
        );
        drawn.app.prompt = Some(Prompt::Tasks(panel));
        commands.borrow_mut().clear();
        drawn.draw();
        assert!(commands.borrow().iter().any(|command| matches!(command,Command::CompactionDetails {targets,..} if targets.iter().any(|target| target.session_id=="member"))), "an expanded member detail requests its body while global disclosure is collapsed");
    }
}

pub(super) fn drawn_text(drawn: &mut Drawn) -> String {
    use crate::ui::render::panel::strip_escapes;
    strip_escapes(&drawn.app.reflow_history(100).join("\n"))
        + &strip_escapes(&drawn.app.frame(drawn.size).live.join("\n"))
        + &strip_escapes(&drawn.emu.rows_text().join("\n"))
}

pub(super) fn retry_at(offset_ms: i64) -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    now.saturating_add_signed(offset_ms)
}

#[test]
pub(super) fn the_working_line_shows_a_running_retry() {
    use crate::model::view::RetryView;
    use dim_agent_types::ModelFailureKind;
    let mut drawn = Drawn::new((160, 40), None, true);
    drawn
        .app
        .switch_session("s1".into(), crate::model::session::SwitchKind::Resumed);
    drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        running: true,
        focus: "main".into(),
        history_complete: true,
        retry: Some(RetryView {
            attempt: 3,
            max_attempts: 8,
            retry_at_ms: retry_at(60_000),
            kind: ModelFailureKind::ServerError,
            reason: Some("The server is overloaded".into()),
        }),
        ..ViewSnapshot::default()
    })));
    drawn.draw();
    let shown = drawn_text(&mut drawn);
    assert!(
        shown.contains("Retrying 3/8 in 60 s · The provider reported a server error: The server is overloaded · Esc stops"),
        "{shown}"
    );

    drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        running: true,
        focus: "main".into(),
        history_complete: true,
        retry: Some(RetryView {
            attempt: 2,
            max_attempts: 8,
            retry_at_ms: 0,
            kind: ModelFailureKind::Network,
            reason: None,
        }),
        ..ViewSnapshot::default()
    })));
    drawn.draw();
    let shown = drawn_text(&mut drawn);
    assert!(
        shown.contains(
            "Waiting for the provider · Could not reach the provider, or the connection dropped · Esc stops"
        ),
        "{shown}"
    );

    drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        running: true,
        focus: "main".into(),
        history_complete: true,
        ..ViewSnapshot::default()
    })));
    drawn.draw();
    let shown = drawn_text(&mut drawn);
    assert!(!shown.contains("Retrying"), "{shown}");
    assert!(shown.contains("working…"), "{shown}");
}

#[test]
pub(super) fn the_working_line_names_the_running_tool_or_its_category() {
    let pending = |name: &str, input: serde_json::Value| {
        let mut row = (*message(false)).clone();
        row.row_id = format!("tool-{name}");
        row.kind = RowKind::ToolCall;
        row.text.clear();
        row.batch = Some("request-1".into());
        row.call_id = Some(format!("call-{name}"));
        row.tool_name = Some(name.into());
        row.tool_input = Some(input);
        row.pending = true;
        std::sync::Arc::new(row)
    };
    let mut drawn = Drawn::new((160, 40), None, true);
    drawn
        .app
        .switch_session("s1".into(), crate::model::session::SwitchKind::Resumed);
    let show_rows = |drawn: &mut Drawn, rows: Vec<std::sync::Arc<ViewRow>>| {
        drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
            session_id: "s1".into(),
            running: true,
            rows,
            focus: "main".into(),
            history_complete: true,
            ..ViewSnapshot::default()
        })));
        drawn.draw();
    };

    show_rows(
        &mut drawn,
        vec![pending(
            "exec",
            serde_json::json!({"command": "cargo test", "title": "Run the CLI tests"}),
        )],
    );
    let shown = drawn_text(&mut drawn);
    assert!(shown.contains("Run the CLI tests"), "{shown}");
    assert!(!shown.contains("working…"), "{shown}");

    show_rows(
        &mut drawn,
        vec![pending("read", serde_json::json!({"path": "src/lib.rs"}))],
    );
    let shown = drawn_text(&mut drawn);
    assert!(shown.contains("Reading file"), "{shown}");
    assert!(!shown.contains("Run the CLI tests"), "{shown}");

    show_rows(&mut drawn, Vec::new());
    let shown = drawn_text(&mut drawn);
    assert!(shown.contains("working…"), "{shown}");
}

#[test]
pub(super) fn an_error_rows_details_join_the_tools_cycle() {
    use crate::model::view::FailureDetail;
    use dim_agent_types::ModelFailureKind;
    let mut error = (*message(false)).clone();
    error.row_id = "error-1".into();
    error.kind = RowKind::Error;
    error.text = "The provider reported a server error: The server is overloaded. Try again later or choose another model.".into();
    error.tone = Some(crate::model::view::RowTone::Danger);
    error.failure = Some(FailureDetail {
        plan_recovery: None,
        kind: ModelFailureKind::ServerError,
        status: Some(503),
        provider_code: Some("overloaded".into()),
        request_id: Some("req-provider".into()),
        attempts: 3,
        waited_ms: 4200,
        retry_after_ms: Some(60_000),
        cause: vec!["upstream 503".into()],
    });
    let mut drawn = attached();
    show(&mut drawn, vec![error.into()]);
    let collapsed = drawn_text(&mut drawn);
    assert!(!collapsed.contains("kind: server_error"), "{collapsed}");
    drawn.app.run_command("tools", "");
    drawn.draw();
    let expanded = drawn_text(&mut drawn);
    for line in [
        "kind: server_error",
        "status: 503",
        "provider code: overloaded",
        "request id: req-provider",
        "tried 3 times over 4.2 s",
        "the provider asked to wait 60 s",
        "cause:",
        "upstream 503",
    ] {
        assert!(expanded.contains(line), "{line:?} missing: {expanded}");
    }
}

#[test]
pub(super) fn member_context_in_both_task_views_preserves_the_leader_reading() {
    use crate::model::session::MemberContext;
    use crate::model::view::{MemberConversationState, MemberTarget};
    for fullscreen in [false, true] {
        let mut drawn = attached();
        drawn.app.fullscreen = fullscreen;
        show(&mut drawn, Vec::new());
        drawn.app.apply(Update::Context(Some(ContextReading {
            input: 10,
            window: 100,
            threshold: 90,
        })));
        let mut task = background_task("member-task", "Member");
        task.kind = TaskKind::Member(MemberTarget::Session("member".into()));
        let mut panel = TasksPanel::new(drawn.app.snapshot.as_ref().unwrap(), None);
        let projection_id = panel.projection_id;
        panel.open_card(task);
        let target = panel.member_target().unwrap().1;
        drawn.app.prompt = Some(Prompt::Tasks(panel));
        for (context, expected, warning) in [
            (MemberContext::Unanswered, "until the model answers", false),
            (
                MemberContext::Waiting,
                "after the next model request",
                false,
            ),
            (
                MemberContext::Unavailable,
                "Context usage unavailable",
                false,
            ),
            (
                MemberContext::Reading(ContextReading {
                    input: 72000,
                    window: 100000,
                    threshold: 80000,
                }),
                "Context 72K / 100K (72%)",
                true,
            ),
            (
                MemberContext::Reading(ContextReading {
                    input: 99999,
                    window: 100000,
                    threshold: 0,
                }),
                "Context 99.9K / 100K (99%)",
                false,
            ),
        ] {
            drawn.app.apply(Update::MemberConversation {
                projection_id,
                session_id: "member".into(),
                target: target.clone(),
                snapshot: Box::default(),
                state: MemberConversationState::Live,
                model: None,
                context: Some(context),
            });
            let live = drawn.app.frame((120, 40)).live.join("\n");
            assert!(live.contains(expected), "{live}");
            assert_eq!(
                live.contains("near the compaction threshold"),
                warning,
                "{live}"
            );
            assert_eq!(drawn.app.context_label().as_deref(), Some("10 / 100"));
        }
    }
}

#[test]
pub(super) fn member_plan_links_use_the_known_account_after_a_read_error() {
    use crate::model::view::{
        FailureDetail, MemberConversationState, MemberTarget, PlanRecovery, TaskKind,
    };
    let mut error = (*message(false)).clone();
    error.kind = RowKind::Error;
    error.text = "Your plan has expired.".into();
    error.failure = Some(FailureDetail {
        plan_recovery: Some(PlanRecovery::Expired),
        kind: dim_agent_types::ModelFailureKind::QuotaExhausted,
        status: Some(402),
        provider_code: None,
        request_id: None,
        attempts: 1,
        waited_ms: 0,
        retry_after_ms: None,
        cause: Vec::new(),
    });
    let error = std::sync::Arc::new(error);
    for fullscreen in [false, true] {
        let mut drawn = attached();
        drawn.app.fullscreen = fullscreen;
        show(&mut drawn, Vec::new());
        drawn
            .app
            .apply(Update::Login(Ok(Some(crate::model::session::Account {
                issuer: "https://enterprise.example.test".into(),
                subject: "test".into(),
                email: None,
                name: None,
            }))));
        drawn
            .app
            .apply(Update::Login(Err("Account read timed out".into())));
        let mut task = background_task("member-task", "Member");
        task.kind = TaskKind::Member(MemberTarget::Session("member".into()));
        let mut panel = TasksPanel::new(drawn.app.snapshot.as_ref().unwrap(), None);
        panel.open_card(task);
        panel.member(
            "member",
            Box::new(ViewSnapshot {
                session_id: "member".into(),
                rows: vec![error.clone()],
                ..Default::default()
            }),
            MemberConversationState::Live,
            None,
            None,
        );
        drawn.app.prompt = Some(Prompt::Tasks(panel));
        let frame = drawn.app.frame(drawn.size);
        let rows = if fullscreen {
            drawn.app.rows(1, drawn.size.0 as usize)
        } else {
            frame.live
        };
        let rendered = rows.join("\n");
        assert!(
            rendered.contains("\x1b]8;;https://enterprise.example.test/console/subscription\x1b\\"),
            "{rendered}"
        );
        assert!(
            rendered.contains("\x1b]8;;https://enterprise.example.test/console/pricing\x1b\\"),
            "{rendered}"
        );
    }
}

#[test]
pub(super) fn a_startup_failure_before_the_first_switch_keeps_the_requested_session_and_invocation()
{
    let mut drawn = Drawn::new((400, 40), None, true);
    drawn.app.invocation = r"'C:\Program Files\dimcode\dimcode.exe' --home 'D:\my home'".into();
    drawn.app.startup_session = Some("s9".into());
    drawn.app.apply(Update::StartupFailed {
        message: "Cannot reach the App Server: the Windows network stack could not allocate a socket buffer (WSAENOBUFS). (os error 10055)".into(),
        resumable: true,
    });
    drawn.draw();
    let shown = drawn_text(&mut drawn);
    assert!(
        shown.contains(
            r"Exit and run: 'C:\Program Files\dimcode\dimcode.exe' --home 'D:\my home' --resume s9"
        ),
        "{shown}"
    );
    assert!(shown.contains("os error 10055"), "{shown}");
    drawn.key(KeyCode::Enter);
    let notice = drawn_text(&mut drawn);
    assert!(
        notice.contains("Could not open this Session; draft kept. Exit and resume this Session."),
        "{notice}"
    );
}

#[test]
pub(super) fn a_startup_failure_without_a_session_offers_a_fresh_retry() {
    let mut drawn = Drawn::new((400, 40), None, true);
    drawn.app.invocation = "dima --home '/tmp/h'".into();
    drawn.app.apply(Update::StartupFailed {
        message: "x".into(),
        resumable: true,
    });
    drawn.draw();
    let shown = drawn_text(&mut drawn);
    assert!(
        shown.contains("Exit and run: dima --home '/tmp/h'"),
        "{shown}"
    );
    assert!(!shown.contains("--resume"), "{shown}");
    drawn.key(KeyCode::Enter);
    let notice = drawn_text(&mut drawn);
    assert!(
        notice.contains("Could not open this Session; draft kept. Exit and start again."),
        "{notice}"
    );
}

#[test]
pub(super) fn a_startup_failure_keeps_the_interface_up_while_the_composer_holds_text() {
    let mut drawn = Drawn::new((400, 40), None, true);
    drawn.app.invocation = "dima".into();
    drawn.app.apply(Update::Reconnecting);
    assert!(drawn.app.reconnecting);
    drawn.app.apply(Update::StartupFailed {
        message: "x".into(),
        resumable: true,
    });
    assert!(!drawn.app.reconnecting);
    assert_eq!(drawn.app.exit_code, Some(1));
    drawn.app.composer.restore(dim_agent_types::UserInput {
        content: vec![dim_agent_types::ContentBlock::Text {
            text: "typed".into(),
        }],
    });
    drawn.app.apply(Update::StartupFailed {
        message: "x".into(),
        resumable: true,
    });
    assert_eq!(drawn.app.exit_code, None);
    assert_eq!(drawn.app.composer.text(), "typed");
}

#[test]
pub(super) fn a_retry_command_targets_the_selected_computer_address_after_the_program() {
    assert_eq!(
        retry_invocation("dima --home 'D:\\my home'", "dima", None),
        "dima --home 'D:\\my home'"
    );
    assert_eq!(
        retry_invocation(
            "dima --home 'D:\\my home'",
            "dima",
            Some("lan://192.168.1.5:8787")
        ),
        "dima --target 'lan://192.168.1.5:8787' --home 'D:\\my home'"
    );
    let spaced = if cfg!(windows) {
        "& 'C:\\Program Files\\dim\\dimcode.exe'"
    } else {
        "'C:\\Program Files\\dim\\dimcode.exe'"
    };
    assert_eq!(
        retry_invocation(
            &format!("{spaced} --home /tmp/h"),
            spaced,
            Some("lan://[::1]:8787")
        ),
        format!("{spaced} --target 'lan://[::1]:8787' --home /tmp/h")
    );
}

#[test]
pub(super) fn a_refused_protocol_version_offers_no_resume_command() {
    for (resumable, offered) in [(true, true), (false, false)] {
        let mut drawn = Drawn::new((400, 40), None, true);
        drawn.app.invocation = "dimcode".into();
        drawn.app.switch_session("s1".into(), SwitchKind::Resumed);
        drawn.app.apply(Update::StartupFailed {
            message: "Session was created by protocol version 5; this connection speaks 4".into(),
            resumable,
        });
        drawn.draw();
        let shown = drawn_text(&mut drawn);
        assert_eq!(shown.contains("Exit and run:"), offered, "{shown}");
        assert_eq!(
            shown.contains("Could not open this Session; draft kept. Exit and run:"),
            offered,
            "{shown}"
        );
        assert!(!shown.contains("Disconnected;"), "{shown}");
        assert_eq!(shown.contains("dimcode --resume s1"), offered, "{shown}");
        drawn.key(KeyCode::Enter);
        let notice = drawn_text(&mut drawn);
        assert_eq!(
            notice.contains("Exit and resume this Session."),
            offered,
            "{notice}"
        );
        if !offered {
            assert!(notice.contains("Cannot open this Session"), "{notice}");
        }
    }
}

#[test]
pub(super) fn resume_draws_one_page_in_a_repository_with_several_worktrees() {
    use crate::model::session::{SessionItem, SessionsScope};

    let root = tempfile::tempdir().unwrap();
    let launch = root.path().join("main");
    let sibling = root.path().join("fix");
    std::fs::create_dir_all(&launch).unwrap();
    std::fs::create_dir_all(&sibling).unwrap();
    let set = vec![
        launch.to_string_lossy().into_owned(),
        sibling.to_string_lossy().into_owned(),
    ];

    let item = |id: &str, title: &str, cwd: &std::path::Path| SessionItem {
        id: id.into(),
        title: Some(title.into()),
        preview: None,
        cwd: cwd.to_string_lossy().into_owned(),
        updated_at: u64::MAX,
        model: "p/m".into(),
        origin: None,
        closed: false,
    };
    let here = item("s-here", "Fix the failing test", &launch);
    let also = item("s-also", "Retry the flaky test", &launch);
    let there = item("s-there", "Update the cache", &sibling);

    let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let mut drawn = Drawn::new((100, 30), None, true);
    drawn.app.host = Box::new(Recorder(sent.clone()));

    const MARKS: [&str; 6] = [
        "Sessions · This workspace",
        "Sessions · This repository",
        "Loading sessions...",
        "Fix the failing test",
        "Retry the flaky test",
        "Update the cache",
    ];
    let states = |drawn: &mut Drawn| -> Vec<&'static str> {
        drawn.draw();
        let text = drawn.emu.rows_text().join("\n");
        MARKS
            .iter()
            .copied()
            .filter(|mark| text.contains(mark))
            .collect()
    };
    let reads = |sent: &std::rc::Rc<std::cell::RefCell<Vec<Command>>>| {
        let mut commands = sent.borrow_mut();
        let reads: Vec<(String, SessionsScope)> = commands
            .iter()
            .filter_map(|command| match command {
                Command::ListSessions {
                    id, scope, cursor, ..
                } => {
                    assert!(cursor.is_none(), "a first page carries no cursor");
                    Some((id.clone(), scope.clone()))
                }
                _ => None,
            })
            .collect();
        commands.clear();
        reads
    };
    let pressed = |drawn: &mut Drawn, sent: &std::rc::Rc<std::cell::RefCell<Vec<Command>>>| {
        sent.borrow_mut().clear();
        drawn.key(KeyCode::Enter);
        let picked = sent.borrow_mut().iter().find_map(|command| match command {
            Command::Resume(id) => Some(id.clone()),
            _ => None,
        });
        sent.borrow_mut().clear();
        picked.expect("Enter resumes the selected row")
    };

    let open_picker = |drawn: &mut Drawn| {
        sent.borrow_mut().clear();
        typed(&mut drawn.app, "/resume");
        drawn.key(KeyCode::Enter);
        sent.borrow()
            .iter()
            .find_map(|command| match command {
                Command::FindRepository { picker } => Some(*picker),
                _ => None,
            })
            .expect("opening /resume starts repository discovery")
    };
    let closed = open_picker(&mut drawn);
    drawn.key(KeyCode::Esc);
    drawn.key(KeyCode::Esc);
    drawn.key(KeyCode::Esc);
    let mut sequence: Vec<(&str, Vec<&'static str>)> = Vec::new();
    for open in 1..=2 {
        let picker = open_picker(&mut drawn);
        sequence.push(("opened", states(&mut drawn)));

        let asked = reads(&sent);
        assert_eq!(
            asked.len(),
            1,
            "open {open}: one read is asked for at open: {asked:?}"
        );
        assert!(
            matches!(asked[0].1, SessionsScope::Local(None)),
            "open {open}: the opening read lists the exact launch workspace: {asked:?}"
        );
        if open == 1 {
            drawn.app.apply(Update::RepositoryWorkspaces {
                picker: closed,
                workspaces: set.clone(),
            });
            drawn.app.tick();
            assert_eq!(
                states(&mut drawn),
                ["Sessions · This workspace", "Loading sessions..."]
            );
            assert!(
                reads(&sent).is_empty(),
                "late Git results must not replace the reopened picker's page"
            );
        }
        drawn.app.apply(Update::Sessions {
            id: asked[0].0.clone(),
            paged: true,
            result: Ok((vec![here.clone(), also.clone()], None)),
        });
        sequence.push(("first page", states(&mut drawn)));

        drawn.key(KeyCode::Down);
        drawn.app.apply(Update::RepositoryWorkspaces {
            picker,
            workspaces: set.clone(),
        });
        let answered = states(&mut drawn);
        assert!(
            !answered.contains(&"Loading sessions..."),
            "open {open}: the git answer does not clear the drawn page: {answered:?}"
        );
        sequence.push(("git answer", answered));

        drawn.app.tick();
        let widened = reads(&sent);
        assert!(
            matches!(
                widened.as_slice(),
                [(_, SessionsScope::Local(Some(asked)))] if *asked == set
            ),
            "open {open}: the wider scope reads its first page: {widened:?}"
        );
        drawn.app.apply(Update::Sessions {
            id: widened[0].0.clone(),
            paged: true,
            result: Ok((vec![here.clone(), there.clone(), also.clone()], None)),
        });
        sequence.push(("wider page", states(&mut drawn)));
        assert_eq!(
            pressed(&mut drawn, &sent),
            "s-also",
            "open {open}: the selection stays on its row, now the third"
        );
    }

    for open in 1..=2 {
        let state = |label: &str| -> &Vec<&'static str> {
            sequence
                .iter()
                .filter_map(|(recorded, states)| (*recorded == label).then_some(states))
                .nth(open - 1)
                .unwrap_or_else(|| panic!("open {open} {label} was not recorded: {sequence:#?}"))
        };
        assert_eq!(
            state("opened"),
            &["Sessions · This workspace", "Loading sessions..."],
            "open {open} opens on the launch workspace"
        );
        assert_eq!(
            state("wider page"),
            &[
                "Sessions · This repository",
                "Fix the failing test",
                "Retry the flaky test",
                "Update the cache",
            ],
            "open {open} ends on the repository's page without a second loading line"
        );
    }
}

pub(super) fn window_rows(count: usize) -> Vec<std::sync::Arc<ViewRow>> {
    (0..count)
        .map(|n| {
            std::sync::Arc::new(ViewRow {
                row_id: format!("u{n}"),
                branch_id: None,
                provisional_id: None,
                kind: RowKind::UserMessage,
                display: None,
                text: format!("ask {n}"),
                text_revision: 0,
                streaming: false,
                replaceable: false,
                elapsed_ms: None,
                tone: None,
                call_id: None,
                tool_lookup_done: false,
                tool_name: None,
                tool_input: None,
                batch: None,
                parent_call_id: None,
                pending: false,
                parked: false,
                result_text: None,
                result_is_error: false,
                diff: None,
                exit_code: None,
                member: None,
                cut: Some(n as u64),
                line: None,
                parent_row: None,
                compaction: None,
                failure: None,
                reportable: false,
                review: None,
            })
        })
        .collect()
}

pub(super) fn older_rows(count: usize) -> Vec<std::sync::Arc<ViewRow>> {
    (0..count)
        .map(|n| {
            let mut row = (*window_rows(1)[0]).clone();
            row.row_id = format!("old{n}");
            row.text = format!("older {n}");
            std::sync::Arc::new(row)
        })
        .collect()
}

pub(super) fn fullscreen_app() -> (App, std::rc::Rc<std::cell::RefCell<Vec<Command>>>) {
    let theme = test_theme();
    let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let mut app = App::new(
        Box::new(Recorder(sent.clone())),
        MarkdownRenderer::new(&theme),
        theme.palette.clone(),
        std::path::PathBuf::from("/tmp"),
        "/work".into(),
    );
    app.fullscreen = true;
    app.snapshot = Some(ViewSnapshot {
        session_id: "s1".into(),
        rows: window_rows(HISTORY_WINDOW),
        focus: "main".into(),
        history_complete: true,
        ..ViewSnapshot::default()
    });
    app.window_floor = 0;
    app.history_floor = 0;
    (app, sent)
}

pub(super) fn show_window(drawn: &mut Drawn, rows: Vec<std::sync::Arc<ViewRow>>) {
    let earlier = drawn
        .app
        .snapshot
        .as_ref()
        .map_or(Earlier::AtStart, |snapshot| snapshot.earlier);
    drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        rows,
        focus: "main".into(),
        history_complete: true,
        earlier,
        ..ViewSnapshot::default()
    })));
}

pub(super) fn drawn_messages(app: &App) -> Vec<(String, String)> {
    let snapshot = app.snapshot.as_ref().expect("a drawn window");
    snapshot
        .rows
        .iter()
        .filter(|row| row.kind.is_message())
        .skip(app.hidden_messages())
        .map(|row| (row.row_id.clone(), row.text.clone()))
        .collect()
}

pub(super) fn drawn_top(app: &App) -> String {
    drawn_messages(app)
        .into_iter()
        .next()
        .expect("a drawn page")
        .1
}

pub(super) fn row_index(app: &App, id: &str) -> usize {
    app.snapshot
        .as_ref()
        .expect("a drawn window")
        .rows
        .iter()
        .position(|row| row.row_id == id)
        .unwrap_or_else(|| panic!("{id} is not in the snapshot"))
}

#[test]
pub(super) fn follow_floors_keeps_each_floor_on_its_row_through_prepend_append_and_trim() {
    let mut drawn = Drawn::new((80, 40), None, true);
    drawn.app.fullscreen = true;
    drawn
        .app
        .switch_session("s1".into(), crate::model::session::SwitchKind::Resumed);
    show_window(&mut drawn, window_rows(2 * HISTORY_WINDOW));
    drawn.draw();
    assert_eq!(
        drawn_top(&drawn.app),
        "ask 100",
        "the window opens on the newest page"
    );
    assert_eq!(drawn.app.hidden_messages(), HISTORY_WINDOW);
    let mut rows = older_rows(HISTORY_WINDOW);
    rows.extend(window_rows(2 * HISTORY_WINDOW));
    show_window(&mut drawn, rows);
    assert_eq!(drawn_top(&drawn.app), "ask 100", "a prepend moves no row");
    assert_eq!(drawn.app.hidden_messages(), 2 * HISTORY_WINDOW);
    let mut rows = older_rows(HISTORY_WINDOW);
    rows.extend(window_rows(2 * HISTORY_WINDOW + 1));
    show_window(&mut drawn, rows.clone());
    assert_eq!(drawn_top(&drawn.app), "ask 100", "an append moves no row");
    let trimmed = HISTORY_WINDOW / 2;
    show_window(&mut drawn, rows[trimmed..].to_vec());
    assert_eq!(drawn_top(&drawn.app), "ask 100", "a trim moves no row");
    assert_eq!(
        row_index(&drawn.app, "u100"),
        2 * HISTORY_WINDOW - trimmed,
        "the top message moved down by the number of rows trimmed"
    );
    show_window(&mut drawn, window_rows(HISTORY_WINDOW));
    assert_eq!(drawn.app.hidden_messages(), 0);
    assert_eq!(drawn_top(&drawn.app), "ask 0", "the first row is drawn");
    let mut rows = older_rows(HISTORY_WINDOW);
    rows.extend(window_rows(HISTORY_WINDOW));
    show_window(&mut drawn, rows);
    assert_eq!(
        drawn_top(&drawn.app),
        "ask 0",
        "the first row follows a prepend"
    );
    assert_eq!(drawn.app.hidden_messages(), HISTORY_WINDOW);
    let mut gone = Drawn::new((80, 40), None, true);
    gone.app
        .switch_session("s1".into(), crate::model::session::SwitchKind::Resumed);
    let mut rows = older_rows(HISTORY_WINDOW);
    rows.extend(window_rows(2 * HISTORY_WINDOW));
    let survived = rows[2 * HISTORY_WINDOW + 3].text.clone();
    show_window(&mut gone, rows.clone());
    gone.draw();
    assert_eq!(drawn_top(&gone.app), "ask 100");
    show_window(&mut gone, rows[2 * HISTORY_WINDOW + 3..].to_vec());
    assert_eq!(
        drawn_top(&gone.app),
        survived,
        "the first surviving row after the gone one takes over"
    );
    assert_eq!(gone.app.hidden_messages(), 0);
}

#[test]
pub(super) fn follow_floors_leaves_an_unarmed_window_alone() {
    let page = |rows: Vec<std::sync::Arc<ViewRow>>| {
        let mut drawn = Drawn::new((80, 40), None, true);
        drawn.app.fullscreen = true;
        drawn
            .app
            .switch_session("s1".into(), crate::model::session::SwitchKind::Resumed);
        show_window(&mut drawn, window_rows(2 * HISTORY_WINDOW));
        show_window(&mut drawn, rows);
        drawn.draw();
        drawn_messages(&drawn.app)
    };
    let straight = page(window_rows(2 * HISTORY_WINDOW));
    let mut rows = older_rows(HISTORY_WINDOW);
    rows.extend(window_rows(2 * HISTORY_WINDOW));
    assert_eq!(
        page(rows),
        straight,
        "a prepend before the first frame draws the same page"
    );
}

#[test]
pub(super) fn show_earlier_requests_unread_history_and_reports_the_start() {
    let mut drawn = Drawn::new((80, 40), None, true);
    drawn.app.fullscreen = true;
    let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    drawn.app.host = Box::new(Recorder(sent.clone()));
    drawn.app.snapshot = Some(ViewSnapshot {
        session_id: "s1".into(),
        rows: window_rows(HISTORY_WINDOW),
        focus: "main".into(),
        history_complete: true,
        earlier: Earlier::Unread,
        ..ViewSnapshot::default()
    });
    drawn.draw();
    assert_eq!(drawn.app.hidden_messages(), 0);
    let before = drawn.transcript();
    drawn.app.show_earlier(false);
    assert_eq!(sent.borrow().len(), 1, "an unread prefix is requested");
    assert!(matches!(
        sent.borrow()[0],
        Command::Earlier {
            report_start: false,
            ..
        }
    ));
    drawn.app.show_earlier(true);
    assert!(matches!(
        sent.borrow()[1],
        Command::Earlier {
            report_start: true,
            ..
        }
    ));
    drawn.draw();
    assert_eq!(drawn.transcript(), before, "the request draws nothing");
    let queued = drawn.app.snapshot.as_ref().unwrap().clone();
    drawn.app.apply(Update::Snapshot(Box::new(queued)));
    let mut rows = window_rows(HISTORY_WINDOW);
    let mut live = (*window_rows(1)[0]).clone();
    live.row_id = "live".into();
    live.text = "streamed".into();
    rows.push(std::sync::Arc::new(live));
    drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        rows,
        focus: "main".into(),
        history_complete: true,
        earlier: Earlier::Reading,
        ..ViewSnapshot::default()
    })));
    drawn.draw();
    assert!(
        !drawn.transcript().contains("older "),
        "a live snapshot draws no page: {}",
        drawn.transcript()
    );
    let mut rows = older_rows(HISTORY_WINDOW);
    rows.extend(window_rows(HISTORY_WINDOW));
    let mut live = (*window_rows(1)[0]).clone();
    live.row_id = "live".into();
    live.text = "streamed".into();
    rows.push(std::sync::Arc::new(live));
    drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        rows,
        focus: "main".into(),
        history_complete: true,
        earlier: Earlier::Unread,
        ..ViewSnapshot::default()
    })));
    drawn.draw();
    let text = drawn.transcript();
    assert!(text.contains("older 0"), "the landed page is drawn: {text}");
    assert_eq!(
        drawn.app.hidden_messages(),
        0,
        "the page is drawn, nothing left hidden"
    );
    assert_eq!(drawn_top(&drawn.app), "older 0");
    let join = drawn.app.block_of(&window_rows(1)[0]).unwrap();
    assert_eq!(drawn.app.jump, Some(Jump::Before(join)));
    sent.borrow_mut().clear();
    drawn.app.snapshot.as_mut().unwrap().earlier = Earlier::Reading;
    drawn.app.show_earlier(false);
    assert!(sent.borrow().is_empty(), "a read in flight is not repeated");

    let mut drawn = Drawn::new((80, 40), None, true);
    let (app, sent) = fullscreen_app();
    drawn.app = app;
    drawn.app.show_earlier(false);
    assert!(sent.borrow().is_empty(), "AtStart sends nothing");
    drawn.draw();
    assert!(!drawn.transcript().contains("Beginning of conversation"));
    drawn.app.show_earlier(true);
    drawn.draw();
    assert!(drawn.transcript().contains("Beginning of conversation"));

    let mut rows = older_rows(HISTORY_WINDOW);
    rows.extend(window_rows(HISTORY_WINDOW));
    show_window(&mut drawn, rows);
    drawn.draw();
    let text = drawn.transcript();
    assert!(
        !text.contains("older ") && text.contains("ask 0"),
        "the no-op armed no reveal: {text}"
    );
}

pub(super) fn row_with(
    id: &str,
    text: &str,
    kind: RowKind,
    branch: Option<&str>,
) -> std::sync::Arc<ViewRow> {
    let mut row = (*window_rows(1)[0]).clone();
    row.row_id = id.into();
    row.text = text.into();
    row.kind = kind;
    row.branch_id = branch.map(str::to_owned);
    std::sync::Arc::new(row)
}

pub(super) fn child_snapshot(rows: Vec<std::sync::Arc<ViewRow>>, earlier: Earlier) -> ViewSnapshot {
    ViewSnapshot {
        session_id: "s1".into(),
        rows,
        focus: "child".into(),
        default_branch_id: "child".into(),
        history_complete: true,
        earlier,
        ..ViewSnapshot::default()
    }
}

#[test]
pub(super) fn revealing_earlier_on_main_at_the_top_draws_nothing() {
    let mut drawn = Rendered::new((100, 40), true);
    drawn.app.snapshot = Some(ViewSnapshot {
        session_id: "s1".into(),
        rows: window_rows(HISTORY_WINDOW),
        focus: "main".into(),
        default_branch_id: "main".into(),
        history_complete: true,
        earlier: Earlier::AtStart,
        ..ViewSnapshot::default()
    });
    drawn.app.history_floor = 0;
    drawn.app.window_floor = 0;
    drawn.draw();
    let dropped = drawn.app.dropped;
    let len = drawn.app.history.len();
    let floors = (drawn.app.window_floor, drawn.app.history_floor);
    let screen = drawn.screen_rows();
    let text = drawn.transcript();
    assert!(!drawn.app.reveal_earlier());
    assert_eq!((drawn.app.dropped, drawn.app.history.len()), (dropped, len));
    assert_eq!((drawn.app.window_floor, drawn.app.history_floor), floors);
    assert_eq!(drawn.screen_rows(), screen);
    assert_eq!(drawn.transcript(), text);
}

#[test]
pub(super) fn a_same_batch_tool_does_not_block_the_earlier_request() {
    for fullscreen in [false, true] {
        let mut drawn = Rendered::new((100, 40), fullscreen);
        let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        drawn.app.host = Box::new(Recorder(sent.clone()));
        let tool = |id: &str, call: &str| {
            let mut row = (*window_rows(1)[0]).clone();
            row.row_id = id.into();
            row.kind = RowKind::ToolCall;
            row.branch_id = Some("main".into());
            row.batch = Some("r1".into());
            row.call_id = Some(call.into());
            row.tool_name = Some("read".into());
            std::sync::Arc::new(row)
        };
        let rows = vec![
            row_with("old", "older page", RowKind::UserMessage, Some("main")),
            tool("main:r1:c1", "c1"),
            tool("main:r1:c2", "c2"),
        ];
        drawn.app.apply(Update::Snapshot(Box::new(child_snapshot(
            rows.clone(),
            Earlier::Unread,
        ))));
        drawn.app.awaiting_window = true;
        drawn.app.history_floor = 0;
        drawn.app.window_floor = 0;
        drawn.draw();
        drawn.app.show_earlier(false);
        assert!(
            sent.borrow()
                .iter()
                .any(|command| matches!(command, Command::Earlier { .. })),
            "the second tool of the batch still asks for the earlier page"
        );

        let mut drawn = Rendered::new((100, 40), fullscreen);
        let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        drawn.app.host = Box::new(Recorder(sent.clone()));
        drawn.app.apply(Update::Snapshot(Box::new(child_snapshot(
            rows,
            Earlier::AtStart,
        ))));
        drawn.app.awaiting_window = true;
        drawn.app.history_floor = 0;
        drawn.app.window_floor = 0;
        drawn.draw();
        drawn.app.show_earlier(true);
        drawn.draw();
        assert!(drawn.transcript().contains("Beginning of conversation"));
    }
}

#[test]
pub(super) fn a_reordered_child_does_not_consume_the_next_main_scroll() {
    pub(super) fn reordered(drawn: &mut Rendered) {
        drawn.app.awaiting_window = true;
        let first = vec![
            row_with("r1", "row-one", RowKind::AssistantMessage, Some("main")),
            row_with("c", "child-row", RowKind::UserMessage, None),
        ];
        drawn.app.apply(Update::Snapshot(Box::new(child_snapshot(
            first,
            Earlier::Unread,
        ))));
        drawn.draw();
        let second = vec![
            row_with("r1", "row-one", RowKind::AssistantMessage, Some("main")),
            row_with("q2", "queued-q2", RowKind::UserMessage, Some("main")),
            row_with("c", "child-row", RowKind::UserMessage, None),
        ];
        drawn.app.apply(Update::Snapshot(Box::new(child_snapshot(
            second,
            Earlier::AtStart,
        ))));
        drawn.draw();
    }
    let main_rows = || {
        vec![row_with(
            "main-old",
            "main question",
            RowKind::UserMessage,
            Some("main"),
        )]
    };
    for fullscreen in [false, true] {
        for line_switch in [false, true] {
            for at_start in [false, true] {
                let mut drawn = Rendered::new((100, 40), fullscreen);
                let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
                drawn.app.host = Box::new(Recorder(sent.clone()));
                reordered(&mut drawn);
                if line_switch {
                    drawn.app.switch_line("main".into(), true);
                } else {
                    drawn.app.switch_session("s2".into(), SwitchKind::Resumed);
                }
                let session_id = if line_switch { "s1" } else { "s2" };
                drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
                    session_id: session_id.into(),
                    rows: main_rows(),
                    focus: "main".into(),
                    default_branch_id: "main".into(),
                    history_complete: true,
                    earlier: if at_start {
                        Earlier::AtStart
                    } else {
                        Earlier::Unread
                    },
                    ..ViewSnapshot::default()
                })));
                drawn.app.history_floor = 0;
                drawn.app.window_floor = 0;
                drawn.draw();
                let dropped = drawn.app.dropped;
                let len = drawn.app.history.len();
                let screen = drawn.screen_rows();
                let clears = drawn.clears();
                drawn.app.show_earlier(true);
                assert_eq!(
                    (drawn.app.dropped, drawn.app.history.len()),
                    (dropped, len),
                    "the stale reorder marker does not rebuild the window"
                );
                assert_eq!(drawn.screen_rows(), screen);
                assert_eq!(drawn.clears(), clears);
                assert!(!drawn.app.take_reflow_request());
                if at_start {
                    assert!(sent.borrow().is_empty());
                    drawn.draw();
                    assert!(drawn.transcript().contains("Beginning of conversation"));
                } else {
                    assert!(
                        sent.borrow()
                            .iter()
                            .any(|command| matches!(command, Command::Earlier { .. })),
                        "the first scroll asks for the main page"
                    );
                }
            }
        }
    }

    for fullscreen in [false, true] {
        let mut drawn = Rendered::new((100, 40), fullscreen);
        let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        drawn.app.host = Box::new(Recorder(sent.clone()));
        reordered(&mut drawn);
        drawn.app.apply(Update::Snapshot(Box::new(child_snapshot(
            vec![row_with("c", "child-row", RowKind::UserMessage, None)],
            Earlier::Unread,
        ))));
        drawn.app.awaiting_window = true;
        drawn.app.history_floor = 0;
        drawn.app.window_floor = 0;
        drawn.draw();
        drawn.app.show_earlier(false);
        assert!(
            sent.borrow()
                .iter()
                .any(|command| matches!(command, Command::Earlier { .. })),
            "losing the parent rows clears the stale marker on the same focus"
        );
        assert!(!drawn.app.take_reflow_request());
    }
}

#[test]
pub(super) fn an_inserted_parent_input_rewrites_the_visible_order_after_a_scroll_up() {
    for fullscreen in [false, true] {
        let mut drawn = Rendered::new((100, 40), fullscreen);
        drawn.app.awaiting_window = true;
        drawn.app.pending_boundary = Some(SwitchKind::Resumed);
        let first = vec![
            row_with("r1", "row-one", RowKind::AssistantMessage, Some("main")),
            row_with("r2", "row-two", RowKind::AssistantMessage, Some("main")),
            row_with("c", "child-row", RowKind::UserMessage, None),
        ];
        drawn.app.apply(Update::Snapshot(Box::new(child_snapshot(
            first,
            Earlier::Unread,
        ))));
        drawn.draw();
        let second = vec![
            row_with("r1", "row-one", RowKind::AssistantMessage, Some("main")),
            row_with("q2", "queued-q2", RowKind::UserMessage, Some("main")),
            row_with("r2", "row-two", RowKind::AssistantMessage, Some("main")),
            row_with("c", "child-row", RowKind::UserMessage, None),
        ];
        drawn.app.apply(Update::Snapshot(Box::new(child_snapshot(
            second,
            Earlier::AtStart,
        ))));
        assert!(
            !drawn.app.take_reflow_request(),
            "a late parent row does not rewrite on its own"
        );
        drawn.draw();
        drawn.app.show_earlier(true);
        drawn.draw();
        let text =
            crate::ui::render::panel::strip_escapes(&drawn.app.reflow_history(100).join("\n"));
        let r1 = text.find("row-one").unwrap();
        let q2 = text.find("queued-q2").unwrap();
        let r2 = text.find("row-two").unwrap();
        let c = text.find("child-row").unwrap();
        assert!(r1 < q2 && q2 < r2 && r2 < c, "{text}");
        assert_eq!(text.matches("queued-q2").count(), 1, "{text}");
    }
}

#[test]
pub(super) fn a_late_parent_page_waits_for_the_user_to_scroll_up() {
    for fullscreen in [false, true] {
        let mut drawn = Rendered::new((100, 40), fullscreen);
        drawn.app.awaiting_window = true;
        let child = vec![
            row_with("u0", "ask 0", RowKind::UserMessage, None),
            row_with("live", "live row", RowKind::AssistantMessage, None),
        ];
        drawn.app.apply(Update::Snapshot(Box::new(child_snapshot(
            child.clone(),
            Earlier::Unread,
        ))));
        drawn.draw();
        let dropped = drawn.app.dropped;
        let len = drawn.app.history.len();
        let clears = drawn.clears();
        let screen = drawn.screen_rows();
        let mut rows = vec![
            row_with("main:old1", "older 1", RowKind::UserMessage, Some("main")),
            row_with("main:old0", "older 0", RowKind::UserMessage, Some("main")),
        ];
        rows.extend(child);
        drawn.app.apply(Update::Snapshot(Box::new(child_snapshot(
            rows,
            Earlier::AtStart,
        ))));
        assert!(
            !drawn.app.take_reflow_request(),
            "a late parent page does not redraw on its own"
        );
        drawn.draw();
        assert_eq!((drawn.app.dropped, drawn.app.history.len()), (dropped, len));
        assert_eq!(drawn.clears(), clears, "the scrollback is not cleared");
        assert_eq!(drawn.screen_rows(), screen, "the viewport is unchanged");
        assert!(!drawn.transcript().contains("older 0"));
        drawn.app.show_earlier(true);
        drawn.draw();
        let text = drawn.transcript();
        let one = text.find("older 1").unwrap();
        let zero = text.find("older 0").unwrap();
        let ask = text.find("ask 0").unwrap();
        let live = text.find("live row").unwrap();
        assert!(one < zero && zero < ask && ask < live, "{text}");
        assert_eq!(text.matches("older 0").count(), 1, "{text}");
        assert_eq!(text.matches("live row").count(), 1, "{text}");
    }
}

#[test]
pub(super) fn a_scrolled_up_window_keeps_its_top_row_when_a_parent_page_arrives() {
    for fullscreen in [false, true] {
        let mut drawn = Rendered::new((100, 40), fullscreen);
        drawn.app.awaiting_window = true;
        let child = window_rows(HISTORY_WINDOW + 2);
        drawn.app.apply(Update::Snapshot(Box::new(child_snapshot(
            child.clone(),
            Earlier::Unread,
        ))));
        drawn.draw();
        drawn.app.window_floor = 5;
        drawn.app.history_floor = 5;
        if let Some(full) = &mut drawn.full {
            full.scroll(-7);
        }
        drawn.draw();
        let screen = drawn.screen_rows();
        let clears = drawn.clears();
        let mut rows = vec![
            row_with("main:old1", "older 1", RowKind::UserMessage, Some("main")),
            row_with("main:old0", "older 0", RowKind::UserMessage, Some("main")),
        ];
        rows.extend(child);
        drawn.app.apply(Update::Snapshot(Box::new(child_snapshot(
            rows,
            Earlier::AtStart,
        ))));
        assert!(!drawn.app.take_reflow_request());
        drawn.draw();
        assert_eq!(drawn.clears(), clears);
        assert_eq!(drawn.screen_rows(), screen, "the anchor stays put");
        assert!(
            !drawn.transcript().contains("older 0"),
            "the new prefix stays above"
        );
        drawn.app.show_earlier(true);
        drawn.draw();
        let text = drawn.transcript();
        let one = text.find("older 1").unwrap();
        let zero = text.find("older 0").unwrap();
        let ask = text.find("ask 5").unwrap();
        assert!(one < zero && zero < ask, "{text}");
    }
}

#[test]
pub(super) fn a_new_line_title_counts_only_the_current_lines_messages() {
    let mut line = line_view("b-1", LineState::Working, Some(false));
    line.cut = Some(crate::model::view::LineCut {
        sequence: 9,
        messages: 1,
    });
    let mut snapshot = session_snapshot("b-1", vec![line]);
    let mut inherited = (*window_rows(1)[0]).clone();
    inherited.branch_id = Some("main".into());
    inherited.text = "inherited".into();
    inherited.cut = Some(2);
    let mut own = (*window_rows(1)[0]).clone();
    own.row_id = "own".into();
    own.text = "own".into();
    own.cut = Some(4);
    snapshot.rows = vec![std::sync::Arc::new(inherited), std::sync::Arc::new(own)];
    snapshot.default_branch_id = "b-1".into();
    snapshot.history_complete = true;
    let mut app = App::new(
        Box::new(Idle),
        MarkdownRenderer::new(&test_theme()),
        test_theme().palette.clone(),
        std::path::PathBuf::from("/tmp"),
        "/work".into(),
    );
    app.snapshot = Some(snapshot);
    assert_eq!(app.cut_message_count(6), Some(2));
}

#[test]
pub(super) fn a_main_snapshot_on_reconnect_keeps_the_drawn_window() {
    for fullscreen in [false, true] {
        let mut drawn = Rendered::new((100, 40), fullscreen);
        drawn.app.awaiting_window = true;
        let rows = window_rows(HISTORY_WINDOW);
        let snapshot = ViewSnapshot {
            session_id: "s1".into(),
            rows,
            focus: "main".into(),
            default_branch_id: "main".into(),
            history_complete: true,
            earlier: Earlier::Unread,
            ..ViewSnapshot::default()
        };
        drawn
            .app
            .apply(Update::Snapshot(Box::new(snapshot.clone())));
        drawn.draw();
        drawn.app.set_notice("a local note");
        drawn.draw();
        let dropped = drawn.app.dropped;
        let len = drawn.app.history.len();
        let floors = (drawn.app.window_floor, drawn.app.history_floor);
        let screen = drawn.screen_rows();
        let clears = drawn.clears();
        drawn.app.apply(Update::Snapshot(Box::new(snapshot)));
        assert!(
            !drawn.app.take_reflow_request(),
            "a reconnect snapshot does not rewrite on its own"
        );
        drawn.draw();
        assert_eq!((drawn.app.dropped, drawn.app.history.len()), (dropped, len));
        assert_eq!((drawn.app.window_floor, drawn.app.history_floor), floors);
        assert_eq!(drawn.screen_rows(), screen);
        assert_eq!(drawn.clears(), clears);
        assert!(drawn.transcript().contains("a local note"));
    }
}

#[test]
pub(super) fn the_first_frame_can_hold_the_parent_the_child_and_the_resumed_line() {
    for fullscreen in [false, true] {
        let mut drawn = Rendered::new((100, 40), fullscreen);
        drawn.app.awaiting_window = true;
        drawn.app.pending_boundary = Some(SwitchKind::Resumed);
        let rows = vec![
            row_with(
                "main:q1",
                "first question",
                RowKind::UserMessage,
                Some("main"),
            ),
            row_with(
                "main:a1",
                "first answer",
                RowKind::AssistantMessage,
                Some("main"),
            ),
            row_with("child:q2", "edited question", RowKind::UserMessage, None),
            row_with("child:a2", "edited answer", RowKind::AssistantMessage, None),
        ];
        drawn.app.apply(Update::Snapshot(Box::new(child_snapshot(
            rows,
            Earlier::AtStart,
        ))));
        drawn.draw();
        let text = drawn.transcript();
        let question = text.find("first question").unwrap();
        let answer = text.find("first answer").unwrap();
        let edited = text.find("edited question").unwrap();
        let reply = text.find("edited answer").unwrap();
        assert!(
            question < answer && answer < edited && edited < reply,
            "{text}"
        );
        assert!(text.contains("resumed"), "{text}");
    }
}

#[test]
pub(super) fn a_page_longer_than_one_window_leaves_the_rest_behind_the_load_more_row() {
    let (mut app, sent) = fullscreen_app();
    app.snapshot.as_mut().unwrap().earlier = Earlier::Unread;
    app.show_earlier(false);
    assert_eq!(sent.borrow().len(), 1);
    let mut rows = older_rows(HISTORY_WINDOW + 10);
    rows.extend(window_rows(HISTORY_WINDOW));
    app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        rows,
        focus: "main".into(),
        history_complete: true,
        earlier: Earlier::Unread,
        ..ViewSnapshot::default()
    })));
    app.frame((80, 40));
    assert_eq!(app.hidden_messages(), 10, "one window of the page is drawn");
    let at = app
        .history
        .iter()
        .position(|block| matches!(block, Block::LoadMore(_)))
        .expect("the load-more row");
    assert!(
        matches!(app.history[at], Block::LoadMore(10)),
        "the load-more row names the ten the window does not draw"
    );
    assert!(
        matches!(&app.history[at + 1], Block::User { text, .. } if text == "older 10"),
        "the page is drawn from the first row the window does not hide"
    );
    app.show_earlier(false);
    assert_eq!(sent.borrow().len(), 1, "no second read is requested");
    assert_eq!(app.hidden_messages(), 0, "the rest of the page is drawn");
}

#[test]
pub(super) fn a_line_jump_to_a_message_that_earlier_read_prints_it() {
    let (mut app, _sent) = fullscreen_app();
    app.fullscreen = false;
    let mut rows = older_rows(HISTORY_WINDOW);
    rows.extend(window_rows(HISTORY_WINDOW));
    app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        rows,
        focus: "main".into(),
        history_complete: true,
        ..ViewSnapshot::default()
    })));
    assert_eq!(
        app.history_floor, HISTORY_WINDOW,
        "the scrollback floor followed its row below the prepended page"
    );
    app.jump_to(0);
    assert_eq!(
        app.history_request,
        Some((0, HISTORY_WINDOW)),
        "the jump schedules the page instead of saying it is already shown"
    );
}

pub(super) struct IsolatedHome(pub(super) tempfile::TempDir);

impl Drop for IsolatedHome {
    fn drop(&mut self) {
        history::flush();
    }
}

pub(super) fn isolated_line_app(
    fullscreen: bool,
) -> (
    App,
    std::rc::Rc<std::cell::RefCell<Vec<Command>>>,
    IsolatedHome,
) {
    let home = IsolatedHome(tempfile::tempdir().unwrap());
    let work = home.0.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let theme = test_theme();
    let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let mut app = App::new(
        Box::new(Recorder(sent.clone())),
        MarkdownRenderer::new(&theme),
        theme.palette.clone(),
        home.0.path().to_path_buf(),
        work.to_string_lossy().into_owned(),
    );
    app.fullscreen = fullscreen;
    app.window_floor = 0;
    app.history_floor = 0;
    (app, sent, home)
}

pub(super) fn line_title_snapshot(offers_title: bool, running: bool) -> ViewSnapshot {
    use crate::model::view::TurnEnd;

    ViewSnapshot {
        session_id: "s1".into(),
        projection_id: 7,
        focus: "main".into(),
        running,
        history_complete: true,
        branch_create_title: offers_title,
        ended: Some((9, TurnEnd::Completed)),
        rows: vec![
            std::sync::Arc::new(ViewRow {
                row_id: "u1".into(),
                branch_id: None,
                provisional_id: None,
                kind: RowKind::UserMessage,
                display: None,
                text: "first ask".into(),
                text_revision: 0,
                streaming: false,
                replaceable: false,
                elapsed_ms: None,
                tone: None,
                call_id: None,
                tool_lookup_done: false,
                tool_name: None,
                tool_input: None,
                batch: None,
                parent_call_id: None,
                pending: false,
                parked: false,
                result_text: None,
                result_is_error: false,
                diff: None,
                exit_code: None,
                member: None,
                cut: Some(0),
                line: None,
                parent_row: None,
                compaction: None,
                failure: None,
                reportable: false,
                review: None,
            }),
            std::sync::Arc::new(ViewRow {
                row_id: "u2".into(),
                branch_id: None,
                provisional_id: None,
                kind: RowKind::UserMessage,
                display: None,
                text: "Compare the two parser versions.".into(),
                text_revision: 0,
                streaming: false,
                replaceable: false,
                elapsed_ms: None,
                tone: None,
                call_id: None,
                tool_lookup_done: false,
                tool_name: None,
                tool_input: None,
                batch: None,
                parent_call_id: None,
                pending: false,
                parked: false,
                result_text: None,
                result_is_error: false,
                diff: None,
                exit_code: None,
                member: None,
                cut: Some(4),
                line: None,
                parent_row: None,
                compaction: None,
                failure: None,
                reportable: false,
                review: None,
            }),
        ],
        lines: vec![
            LineView {
                id: "main".into(),
                parent: None,
                title: None,
                purpose: String::new(),
                state: LineState::Main,
                running: Some(running),
                branch_point: None,
                cut: None,
            },
            LineView {
                id: "b-titled".into(),
                parent: Some("main".into()),
                title: Some("Parser regression".into()),
                purpose: "Compare the two parser versions.".into(),
                state: LineState::Working,
                running: Some(true),
                branch_point: Some(4),
                cut: Some(crate::model::view::LineCut {
                    sequence: 4,
                    messages: 1,
                }),
            },
        ],
        ..ViewSnapshot::default()
    }
}
