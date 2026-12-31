use super::*;

#[test]
pub(super) fn a_permission_choice_applies_the_preset_and_keeps_it_for_new_sessions() {
    use dim_agent_types::{PermissionPolicy, PermissionPreset};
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
    app.apply(Update::Permissions(Ok(PermissionPolicy {
        preset: PermissionPreset::ReadOnly,
        allowed_tools: vec!["read".into()],
        disallowed_tools: vec!["blocked".into()],
    })));
    app.run_command("permissions", "");
    let rendered = app.frame((112, 40));
    let frame = crate::ui::render::panel::strip_escapes(
        &rendered
            .overlay
            .as_ref()
            .map_or(&rendered.live, |overlay| &overlay.rows)
            .join("\n"),
    );
    for line in [
        "Read only",
        "Workspace write",
        "Full access",
        "Permission mode",
        "Related settings",
        "Writes and commands denied; external reads may ask.",
    ] {
        assert!(frame.contains(line), "{line} is missing: {frame}");
    }
    assert!(!frame.contains("File access"), "{frame}");
    app.handle_input(key(KeyCode::Down));
    app.handle_input(key(KeyCode::Enter));
    assert!(matches!(
        sent.borrow().last(),
        Some(Command::SetPermission {
            change: crate::args::permission::PresetSelection::Preset(
                PermissionPreset::WorkspaceWrite
            ),
            ..
        })
    ));
    app.apply(Update::PermissionSelected(PermissionPreset::WorkspaceWrite));
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(home.path().join("config.json")).unwrap())
            .unwrap();
    assert_eq!(saved, serde_json::json!({"permission":"workspace-write"}));
    assert_eq!(
        app.permission_policy
            .as_ref()
            .expect("the read policy is shown")
            .disallowed_tools,
        ["blocked"]
    );
}

#[test]
pub(super) fn an_unknown_policy_hides_the_outgoing_preset() {
    use dim_agent_types::{PermissionPolicy, PermissionPreset};

    let (mut app, _home) = status_app("local", "fixture-model", None);
    app.apply(Update::Permissions(Ok(PermissionPolicy {
        preset: PermissionPreset::ReadOnly,
        ..Default::default()
    })));
    let (_, _, footer) = composer_chrome(&mut app, 100);
    assert!(footer.contains("⏵⏵ Read only"), "{footer}");

    app.apply(Update::PermissionsUnknown);
    let (_, _, footer) = composer_chrome(&mut app, 100);
    assert!(footer.contains("⏵⏵ Permission unavailable"), "{footer}");

    app.apply(Update::Permissions(Err(
        "permission: unavailable (denied)".into()
    )));
    let (_, _, footer) = composer_chrome(&mut app, 100);
    assert!(footer.contains("⏵⏵ Permission unavailable"), "{footer}");
}

#[cfg(unix)]
#[test]
pub(super) fn a_permission_selection_changes_only_the_footer_and_reports_a_failed_default_save() {
    use dim_agent_types::{PermissionPolicy, PermissionPreset};
    use std::os::unix::fs::PermissionsExt;

    let (mut app, home) = status_app("local", "fixture-model", None);
    let (_, _, footer) = composer_chrome(&mut app, 100);
    assert_eq!(footer.trim(), "⏵⏵ Workspace write");

    app.apply(Update::IsolationBackend(Ok(
        crate::model::session::SandboxBackend {
            unavailable: Some("bubblewrap not found".into()),
            write_only: None,
            strict_workspace: Some(false),
        },
    )));
    let (_, _, footer) = composer_chrome(&mut app, 100);
    assert_eq!(footer.trim(), "⏵⏵ Workspace write · No sandbox");

    app.apply(Update::IsolationBackend(Ok(
        crate::model::session::SandboxBackend {
            unavailable: None,
            write_only: Some("write isolation only".into()),
            strict_workspace: Some(false),
        },
    )));
    for (sandbox, network, expected) in [
        (true, true, "⏵⏵ Workspace write · Write-only sandbox"),
        (true, false, "⏵⏵ Workspace write · Commands refused"),
        (false, false, "⏵⏵ Workspace write · Sandbox off"),
    ] {
        app.apply(Update::Isolation(Ok(
            crate::model::session::ExecutionSnapshot {
                revision: "r0".into(),
                sandbox,
                network,
            },
        )));
        let (_, _, footer) = composer_chrome(&mut app, 100);
        assert_eq!(footer.trim(), expected);
    }

    app.apply(Update::IsolationBackend(Ok(
        crate::model::session::SandboxBackend {
            unavailable: None,
            write_only: None,
            strict_workspace: Some(false),
        },
    )));
    for (sandbox, network, expected) in [
        (false, true, "⏵⏵ Workspace write · Sandbox off"),
        (true, false, "⏵⏵ Workspace write · No network"),
        (true, true, "⏵⏵ Workspace write"),
    ] {
        app.apply(Update::Isolation(Ok(
            crate::model::session::ExecutionSnapshot {
                revision: "r1".into(),
                sandbox,
                network,
            },
        )));
        let (_, _, footer) = composer_chrome(&mut app, 100);
        assert_eq!(footer.trim(), expected);
    }

    app.apply(Update::PermissionSelected(PermissionPreset::FullAccess));
    assert!(app.notice.is_none(), "{:?}", app.notice);
    app.apply(Update::Permissions(Ok(PermissionPolicy {
        preset: PermissionPreset::FullAccess,
        ..Default::default()
    })));
    let (_, _, footer) = composer_chrome(&mut app, 100);
    assert_eq!(footer.trim(), "⏵⏵ Full access");

    app.apply(Update::IsolationBackend(Ok(
        crate::model::session::SandboxBackend {
            unavailable: None,
            write_only: None,
            strict_workspace: Some(false),
        },
    )));

    let writable = std::fs::metadata(home.path()).unwrap().permissions();
    std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
    app.apply(Update::PermissionSelected(PermissionPreset::ReadOnly));
    std::fs::set_permissions(home.path(), writable).unwrap();
    let notice = app
        .notice
        .as_ref()
        .map(|(text, _)| text.as_str())
        .unwrap_or_default();
    assert!(
        notice.starts_with("Permission: read-only applied, but default could not be saved:"),
        "{notice}"
    );
    let saved = std::fs::read_to_string(home.path().join("config.json")).unwrap();
    let saved: serde_json::Value = serde_json::from_str(&saved).unwrap();
    assert_eq!(saved["permission"], "full-access");
}

#[test]
pub(super) fn a_picked_message_opens_a_line_or_forks_main() {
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
    let snapshot = |focus: &str| {
        Update::Snapshot(Box::new(ViewSnapshot {
            session_id: "s1".into(),
            projection_id: 7,
            focus: focus.into(),
            ..ViewSnapshot::default()
        }))
    };
    let key = |code| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, Modifiers::NONE));
    app.apply(snapshot("main"));
    app.draft_line(None, 4, "try RwLock");
    assert!(app.place_label(80).contains("new line from main"));
    app.handle_input(key(KeyCode::Char('!')));
    app.handle_input(key(KeyCode::Enter));
    match sent.borrow().last() {
        Some(Command::OpenLine {
            session_id,
            projection_id,
            parent,
            at,
            prompt,
            ..
        }) => assert_eq!(
            (
                session_id.as_str(),
                *projection_id,
                parent.as_str(),
                *at,
                prompt.as_str()
            ),
            ("s1", 7, "main", 4, "try RwLock!")
        ),
        _ => panic!("the submit opens the line"),
    }
    assert!(app.line_draft.is_none(), "one submit opens one line");
    app.draft_line(None, 4, "again");
    app.handle_input(key(KeyCode::Esc));
    assert!(app.line_draft.is_none() && app.composer.is_empty());

    app.apply(snapshot("b-7c"));
    app.ask_fork(None, 4, "from a line".into(), Some("try RwLock".into()));
    assert!(
        !matches!(app.prompt, Some(Prompt::Fork(_))),
        "a fork copies main only"
    );
    app.apply(snapshot("main"));
    app.ask_fork(None, 4, String::new(), None);
    assert!(
        app.frame((80, 30))
            .live
            .join("\n")
            .contains("after the last turn")
    );
    app.handle_input(key(KeyCode::Char('n')));
    app.ask_fork(None, 4, "try RwLock".into(), Some("try RwLock".into()));
    assert!(
        app.frame((80, 30))
            .live
            .join("\n")
            .contains("before “try RwLock”"),
        "the question names the message"
    );
    app.handle_input(key(KeyCode::Char('n')));
    assert!(app.prompt.is_none());
    let count = sent.borrow().len();
    app.ask_fork(None, 4, "try RwLock".into(), Some("try RwLock".into()));
    app.handle_input(key(KeyCode::Char('y')));
    assert!(matches!(
        sent.borrow()[count..],
        [Command::Fork {
            projection_id: 7,
            at: 4,
            ..
        }]
    ));
    app.apply(Update::Switched {
        session_id: "s2".into(),
        kind: SwitchKind::Forked,
        cwd: None,
    });
    assert_eq!(app.composer.text(), "try RwLock");
}

#[test]
pub(super) fn branch_takes_its_prompt_inline_and_answers_beside() {
    use crate::model::view::TurnEnd;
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
    let snapshot = |side: Option<SideLine>| {
        Update::Snapshot(Box::new(ViewSnapshot {
            session_id: "s1".into(),
            projection_id: 7,
            focus: "main".into(),
            ended: Some((9, TurnEnd::Completed)),
            side,
            ..ViewSnapshot::default()
        }))
    };
    let key = |code| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, Modifiers::NONE));
    let typed = |app: &mut App, text: &str| {
        for c in text.chars() {
            app.handle_input(key(KeyCode::Char(c)));
        }
    };
    let screen = |app: &mut App| {
        app.frame((80, 40))
            .live
            .iter()
            .map(|row| strip_escapes(row))
            .collect::<Vec<_>>()
            .join("\n")
    };
    app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        focus: "main".into(),
        ..ViewSnapshot::default()
    })));
    typed(&mut app, "/branch before any turn ends");
    app.handle_input(key(KeyCode::Enter));
    assert_eq!(
        app.composer.text(),
        "/branch before any turn ends",
        "a line that cannot open keeps its prompt"
    );
    assert!(sent.borrow().is_empty());
    app.composer.clear();
    app.apply(snapshot(None));

    typed(&mut app, "/bra");
    app.handle_input(key(KeyCode::Tab));
    assert_eq!(
        app.composer.text(),
        "/branch ",
        "choosing fills the command"
    );
    assert!(screen(&mut app).contains("/branch <prompt>"));
    app.handle_input(key(KeyCode::Enter));
    assert_eq!(app.composer.text(), "/branch ", "no prompt, nothing sent");
    assert!(sent.borrow().is_empty());

    typed(&mut app, "try the parser");
    app.handle_input(key(KeyCode::Enter));
    assert!(app.composer.is_empty() && app.line_draft.is_none());
    assert!(
        matches!(
            sent.borrow().as_slice(),
            [Command::OpenLine { parent, at: 9, prompt, .. }]
                if parent == "main" && prompt == "try the parser"
        ),
        "one submit opens the line at the end of the shown line"
    );

    let row = |kind, text: &str, tool: Option<&str>| {
        std::sync::Arc::new(ViewRow {
            failure: None,
            reportable: false,
            review: None,
            row_id: text.into(),
            branch_id: None,
            provisional_id: None,
            kind,
            text: text.into(),
            text_revision: 0,
            display: None,
            streaming: false,
            replaceable: false,
            elapsed_ms: None,
            tone: None,
            call_id: None,
            tool_lookup_done: false,
            tool_name: tool.map(Into::into),
            tool_input: tool.map(|_| serde_json::json!({"path": "cache.rs"})),
            batch: tool.map(|_| "q1".into()),
            parent_call_id: None,
            pending: tool.is_some(),
            parked: false,
            result_text: None,
            result_is_error: false,
            diff: None,
            exit_code: None,
            member: None,
            cut: None,
            line: None,
            parent_row: None,
            compaction: None,
        })
    };
    app.apply(snapshot(Some(SideLine {
        id: "b-7c".into(),
        title: None,
        purpose: "try the parser".into(),
        state: LineState::Working,
        rows: vec![
            row(RowKind::UserMessage, "try the parser", None),
            row(RowKind::ToolCall, "", Some("read")),
            row(
                RowKind::StreamingAssistant,
                "The lock is held across the await.",
                None,
            ),
        ],
    })));
    let shown = screen(&mut app);
    assert!(shown.contains("⑂ try the parser · b-7c"), "{shown}");
    assert!(shown.contains("Exploring"), "the process shows: {shown}");
    assert!(shown.contains("The lock is held across the await."));
    assert!(shown.contains("⑂ working…"));
    let long: Vec<_> = (0..200)
        .map(|n| row(RowKind::AssistantMessage, &format!("reply {n}"), None))
        .collect();
    let side = SideLine {
        id: "b-7c".into(),
        title: None,
        purpose: "long".into(),
        state: LineState::Working,
        rows: long,
    };
    let tail = side_reply(
        &side,
        (80, 10),
        Detail::Collapsed,
        None,
        &|_| Some((Detail::Expanded, String::new(), String::new())),
        &app.palette,
        &app.markdown,
    );
    let tail = strip_escapes(&tail.live.join("\n"));
    assert!(
        tail.contains("reply 199") && !tail.contains("reply 150"),
        "{tail}"
    );
    if let Some(side) = app.snapshot.as_mut().and_then(|s| s.side.as_mut()) {
        side.state = LineState::Waiting;
    }
    let shown = screen(&mut app);
    assert!(
        shown.contains("⑂ done") && !shown.contains("waiting"),
        "a line whose turn ended reads done: {shown}"
    );

    app.handle_input(key(KeyCode::Esc));
    assert!(matches!(sent.borrow().last(), Some(Command::CloseSide)));
    assert!(!screen(&mut app).contains("b-7c"), "closed at once");
    let count = sent.borrow().len();
    app.handle_input(key(KeyCode::Esc));
    assert_eq!(sent.borrow().len(), count, "one Esc closes one panel");
}

#[test]
pub(super) fn plugins_commands_reach_the_worker() {
    use crate::model::session::{PluginAction, PluginCandidate, PluginItem};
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
    let last = |sent: &std::cell::RefCell<Vec<Command>>| match sent.borrow().last() {
        Some(Command::ListPlugins) => "list".to_owned(),
        Some(Command::Plugin(action)) => format!("{action:?}"),
        Some(_) => "other".to_owned(),
        None => "none".to_owned(),
    };
    app.run_command("plugins", "");
    assert!(matches!(app.prompt, Some(Prompt::Plugins(_))));
    assert_eq!(last(&sent), "list");
    app.apply(Update::Plugins(Ok(vec![PluginItem {
        name: "web".into(),
        in_use: None,
        off: true,
        locked: false,
        candidates: vec![PluginCandidate {
            id: "default".into(),
        }],
        status: Some("off".into()),
        error: None,
        waiting_for: Vec::new(),
        refused: Vec::new(),
        optional: false,
    }])));
    let key = |code| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, Modifiers::NONE));
    app.handle_input(key(KeyCode::Enter));
    assert_eq!(
        last(&sent),
        format!("{:?}", PluginAction::Enable("web".into()))
    );
    app.apply(Update::PluginResult {
        action: PluginAction::Enable("web".into()),
        result: Ok(Default::default()),
        plugins: Ok(Vec::new()),
    });
    app.handle_input(InputEvent::Key(crate::ui::terminal::KeyEvent::new(
        KeyCode::Char('r'),
        Modifiers::CTRL,
    )));
    assert_eq!(last(&sent), "list");
    app.handle_input(key(KeyCode::Esc));
    assert!(app.prompt.is_none());
    app.run_command("plugins", "install tools/my-tool");
    assert_eq!(
        last(&sent),
        format!(
            "{:?}",
            PluginAction::Install(std::path::Path::new("/work").join("tools/my-tool"))
        )
    );
    let count = sent.borrow().len();
    app.prompt = None;
    app.run_command("plugins", "remove web");
    assert_eq!(sent.borrow().len(), count, "git and remove stay in the CLI");
    assert!(app.prompt.is_none());
}

#[test]
pub(super) fn runtime_commands_reach_the_worker() {
    use crate::model::session::{PluginItem, RuntimeAction, RuntimeItem, RuntimeSource};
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
    let last = |sent: &std::cell::RefCell<Vec<Command>>| match sent.borrow().last() {
        Some(Command::ListRuntimes) => "list".to_owned(),
        Some(Command::Runtime(action)) => format!("{action:?}"),
        Some(_) => "other".to_owned(),
        None => "none".to_owned(),
    };
    let key = |code| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, Modifiers::NONE));
    let node = |status: &str| RuntimeItem {
        name: "node".into(),
        source: RuntimeSource::Download,
        auto: Some(true),
        version: Some("24.21.0".into()),
        status: status.into(),
        reason: None,
    };
    let python = RuntimeItem {
        name: "python".into(),
        source: RuntimeSource::System,
        auto: Some(true),
        version: Some("3.12.15".into()),
        status: "off".into(),
        reason: None,
    };
    let waiting = PluginItem {
        name: "goal".into(),
        in_use: None,
        off: false,
        locked: false,
        candidates: Vec::new(),
        status: Some("pending".into()),
        error: None,
        waiting_for: vec!["session-node".into()],
        refused: Vec::new(),
        optional: false,
    };
    app.run_command("runtime", "");
    assert!(matches!(app.prompt, Some(Prompt::Runtime(_))));
    assert_eq!(last(&sent), "list");
    app.apply(Update::Runtimes {
        result: None,
        runtimes: Ok(vec![node("off"), python.clone()]),
        plugins: Ok(vec![waiting.clone()]),
    });
    app.handle_input(key(KeyCode::Enter));
    assert_eq!(
        last(&sent),
        format!("{:?}", RuntimeAction::Install("node".into()))
    );
    app.apply(Update::Runtimes {
        result: Some(Ok(())),
        runtimes: Ok(vec![node("acquiring"), python.clone()]),
        plugins: Ok(vec![]),
    });
    app.handle_input(key(KeyCode::Char('s')));
    assert_eq!(
        last(&sent),
        format!(
            "{:?}",
            RuntimeAction::Configure {
                name: "node".into(),
                source: Some(RuntimeSource::System),
                auto: None,
            }
        )
    );
    let count = sent.borrow().len();
    let now = Instant::now() + Duration::from_millis(1050);
    assert!(app.tick_at(now), "an acquiring row is read again");
    assert_eq!(last(&sent), "list", "the rows are read once a second");
    assert_eq!(sent.borrow().len(), count + 1);
    assert!(
        !app.tick_at(now + Duration::from_millis(150)),
        "a read inside the second waits"
    );
    assert_eq!(sent.borrow().len(), count + 1);
    app.apply(Update::Runtimes {
        result: None,
        runtimes: Ok(vec![node("ready")]),
        plugins: Ok(vec![]),
    });
    app.handle_input(key(KeyCode::Esc));
    assert!(app.prompt.is_none());

    app.run_command("runtime", "install node");
    assert_eq!(
        last(&sent),
        format!("{:?}", RuntimeAction::Install("node".into()))
    );
    app.run_command("runtime", "source node system");
    assert_eq!(
        last(&sent),
        format!(
            "{:?}",
            RuntimeAction::Configure {
                name: "node".into(),
                source: Some(RuntimeSource::System),
                auto: None,
            }
        )
    );
    app.run_command("runtime", "auto python off");
    assert_eq!(
        last(&sent),
        format!(
            "{:?}",
            RuntimeAction::Configure {
                name: "python".into(),
                source: None,
                auto: Some(false),
            }
        )
    );
    let count = sent.borrow().len();
    app.prompt = None;
    app.run_command("runtime", "source node floppy");
    assert_eq!(sent.borrow().len(), count, "an unknown source is refused");
    assert!(app.notice.is_some());

    app.run_command("plugins", "");
    app.apply(Update::Plugins(Ok(vec![waiting])));
    app.handle_input(key(KeyCode::Enter));
    match &app.prompt {
        Some(Prompt::Runtime(_)) => {}
        _ => panic!("a waiting plugin row opens /runtime"),
    }
    assert_eq!(last(&sent), "list");
}

pub(super) struct Drawn {
    pub(super) app: App,
    pub(super) screen: Screen,
    pub(super) emu: crate::ui::render::testterm::Emu,
    pub(super) size: (u16, u16),
    pub(super) _home: tempfile::TempDir,
}

impl Drawn {
    pub(super) fn new(size: (u16, u16), origin: Option<u16>, synchronized: bool) -> Self {
        Self::with_banner_version(size, origin, synchronized, None)
    }

    pub(super) fn with_banner_version(
        size: (u16, u16),
        origin: Option<u16>,
        synchronized: bool,
        banner_version: Option<&'static str>,
    ) -> Self {
        let home = tempfile::tempdir().unwrap();
        let theme = test_theme();
        let mut app = App::new(
            Box::new(Idle),
            MarkdownRenderer::new(&theme),
            theme.palette.clone(),
            home.path().to_path_buf(),
            "/work".into(),
        );
        app.banner_version = banner_version;
        let mut screen = Screen::new(size, synchronized);
        if let Some(row) = origin {
            screen.set_origin(row);
        }
        let emu = crate::ui::render::testterm::Emu::new(size.0 as usize, size.1 as usize);
        let mut drawn = Self {
            app,
            screen,
            emu,
            size,
            _home: home,
        };
        drawn.draw();
        drawn
    }

    pub(super) fn draw(&mut self) {
        let frame = self.app.frame(self.size);
        let bytes = self.screen.render(&frame, self.size);
        self.emu.feed(&bytes);
    }

    pub(super) fn key(&mut self, code: KeyCode) {
        let key = crate::ui::terminal::KeyEvent::new(code, Modifiers::NONE);
        let _ = self.app.handle(InputEvent::Key(key));
        self.draw();
    }

    pub(super) fn ask(&mut self, call: crate::model::question::Call) {
        self.app.prompt = Some(Prompt::Ask(AskUserPrompt::new(call)));
        self.draw();
    }

    pub(super) fn answered(&mut self) {
        self.app.prompt = None;
        self.draw();
    }

    pub(super) fn anchor(&self) -> usize {
        let rows = self.emu.rows_text();
        let banner = rows
            .iter()
            .rposition(|r| r.contains("Git branch"))
            .map_or(0, |b| b + 2);
        rows.iter()
            .enumerate()
            .skip(banner)
            .find(|(_, r)| r.trim_start().starts_with('╭'))
            .map(|(y, _)| y)
            .unwrap_or_else(|| panic!("no box on screen: {rows:#?}"))
    }

    pub(super) fn scrolled(&self) -> usize {
        self.emu.scrollback.len()
    }

    pub(super) fn transcript(&self) -> String {
        self.emu.transcript().join("\n")
    }

    pub(super) fn show(&mut self, rows: &[(&str, &str)], focus: &str, complete: bool) {
        let rows = rows
            .iter()
            .map(|(id, text)| {
                std::sync::Arc::new(ViewRow {
                    failure: None,
                    reportable: false,
                    review: None,
                    row_id: (*id).into(),
                    branch_id: None,
                    provisional_id: None,
                    kind: RowKind::AssistantMessage,
                    text: (*text).into(),
                    text_revision: 0,
                    display: None,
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
                    cut: None,
                    line: None,
                    parent_row: None,
                    compaction: None,
                })
            })
            .collect();
        self.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
            session_id: "s1".into(),
            rows,
            focus: focus.into(),
            history_complete: complete,
            ..ViewSnapshot::default()
        })));
        self.draw();
    }
}

pub(super) struct Rendered {
    pub(super) app: App,
    pub(super) screen: Screen,
    pub(super) full: Option<FullScreen>,
    pub(super) emu: crate::ui::render::testterm::Emu,
    pub(super) size: (u16, u16),
    pub(super) written: Vec<Vec<u8>>,
    pub(super) _home: tempfile::TempDir,
}

impl Rendered {
    pub(super) fn new(size: (u16, u16), fullscreen: bool) -> Self {
        let home = tempfile::tempdir().unwrap();
        let theme = test_theme();
        let mut app = App::new(
            Box::new(Idle),
            MarkdownRenderer::new(&theme),
            theme.palette.clone(),
            home.path().to_path_buf(),
            "/work".into(),
        );
        app.fullscreen = fullscreen;
        Self {
            app,
            screen: Screen::new(size, true),
            full: fullscreen.then(|| FullScreen::new(size, false)),
            emu: crate::ui::render::testterm::Emu::new(size.0 as usize, size.1 as usize),
            size,
            written: Vec::new(),
            _home: home,
        }
    }

    pub(super) fn draw(&mut self) {
        let reflow = self.app.take_reflow_request();
        let bytes = if let Some(full) = &mut self.full {
            if reflow {
                full.relayout(self.size.0);
            }
            let frame = self.app.frame(self.size);
            full.render(&frame, self.size, &self.app.palette, &self.app)
        } else if reflow {
            let rows = self.app.reflow_history(self.size.0 as usize);
            let frame = self.app.frame(self.size);
            let wanted = self.screen.wanted_for(self.size, frame.live.len());
            let mut bytes = self.screen.rewrite(self.size, &rows, wanted);
            bytes.extend(self.screen.render(&frame, self.size));
            bytes
        } else {
            let frame = self.app.frame(self.size);
            self.screen.render(&frame, self.size)
        };
        self.emu.feed(&bytes);
        self.written.push(bytes);
    }

    pub(super) fn clears(&self) -> usize {
        self.written
            .iter()
            .map(|bytes| {
                bytes
                    .windows(4)
                    .filter(|window| *window == b"\x1b[3J")
                    .count()
            })
            .sum()
    }

    pub(super) fn screen_rows(&self) -> Vec<String> {
        self.emu.rows_text()
    }

    pub(super) fn transcript(&self) -> String {
        self.emu.transcript().join("\n")
    }
}

#[test]
pub(super) fn oauth_links_are_selectable_and_open_without_copy_buttons() {
    use crate::model::session::OauthEvent;
    use crate::ui::render::panel::strip_escapes;

    let url = "https://dimagent.cn/oauth/authorize?state=sample&redirect_uri=http%3A%2F%2Flocalhost%3A54321%2Fauth%2Fcallback&code_challenge=abcdefghijklmnopqrstuvwxyz0123456789";
    let typical = format!("{url}&scope={}", "a".repeat(339 - url.len() - 7));
    let long = format!("{url}&scope={}", "a".repeat(602 - url.len() - 7));
    for fullscreen in [true, false] {
        for (size, url, shortened) in [
            ((80, 24), url, false),
            ((48, 18), url, false),
            ((40, 12), typical.as_str(), true),
            ((48, 18), long.as_str(), true),
        ] {
            for mode in ["opened", "manual", "device", "device_complete"] {
                let mut drawn = Drawn::new(size, None, true);
                drawn.app.fullscreen = fullscreen;
                drawn.app.run_command("login", "");
                if mode.starts_with("device") {
                    drawn.key(KeyCode::Down);
                    drawn.key(KeyCode::Down);
                }
                drawn.key(KeyCode::Enter);
                let (event, expected) = if mode.starts_with("device") {
                    let complete = (mode == "device_complete")
                        .then(|| "https://dimagent.cn/device?code=ABCD-EFGH".to_owned());
                    let target = complete.as_deref().unwrap_or("https://dimagent.cn/device");
                    (
                        OauthEvent::Device {
                            verification_uri: "https://dimagent.cn/device".into(),
                            verification_uri_complete: complete.clone(),
                            user_code: "ABCD-EFGH".into(),
                        },
                        target.to_owned(),
                    )
                } else {
                    (
                        OauthEvent::Url {
                            url: url.into(),
                            opened: mode == "opened",
                        },
                        url.to_owned(),
                    )
                };
                drawn.app.apply(Update::Oauth {
                    attempt: 1_001,
                    event,
                });
                let frame = drawn.app.frame(size);
                let text = if fullscreen {
                    let mut screen = FullScreen::new(size, true);
                    let bytes = screen.render(&frame, size, &drawn.app.palette, &drawn.app);
                    let mut terminal =
                        crate::ui::render::testterm::Emu::new(size.0 as usize, size.1 as usize);
                    terminal.feed(&bytes);
                    terminal.rows_text().join("\n")
                } else {
                    strip_escapes(&frame.live.join("\n"))
                };
                assert!(drawn.app.native_selection());
                if fullscreen {
                    assert!(frame.overlay.as_ref().unwrap().rows.len() <= size.1 as usize);
                }
                let rows = text.lines().collect::<Vec<_>>();
                let start = rows
                    .iter()
                    .position(|row| row.contains("https://dimagent.cn/"))
                    .unwrap();
                let selected = rows[start..]
                    .iter()
                    .take_while(|row| {
                        !row.contains("Callback URL") && !row.contains("Restart device login")
                    })
                    .map(|row| row.trim())
                    .collect::<Vec<_>>()
                    .join("\n");
                assert!(
                    !selected.contains(['│', '|']),
                    "Native selection must not include dialog borders: {selected}"
                );
                if shortened && !mode.starts_with("device") {
                    let prefix = selected.replace('\n', "");
                    assert!(prefix.ends_with('…'));
                    assert!(expected.starts_with(prefix.trim_end_matches('…')));
                } else {
                    assert_eq!(url::Url::parse(&selected).unwrap().as_str(), expected);
                }
                let rendered = if fullscreen {
                    frame.overlay.as_ref().unwrap().rows.join("\n")
                } else {
                    frame.live.join("\n")
                };
                assert!(rendered.contains(&format!("\x1b]8;;{expected}\x1b\\")));
                assert!(!text.contains("Copy OAuth"));
                assert!(!text.contains("Copy verification"));
                if mode.starts_with("device") {
                    assert!(text.contains("ABCD-EFGH"));
                } else {
                    assert!(text.contains("Submit callback"));
                }
                assert!(drawn.app.reports.is_empty(), "no URL in the transcript");
                let Some(Prompt::Login(view)) = &mut drawn.app.prompt else {
                    panic!("the sign-in dialog stays open");
                };
                assert!(matches!(
                    view.handle_key(KeyEvent::new(KeyCode::Enter, Modifiers::NONE)),
                    Effect::OpenUrl(url) if url == expected
                ));
                if !mode.starts_with("device") {
                    view.handle_key(KeyEvent::new(KeyCode::Down, Modifiers::NONE));
                    let frame = drawn.app.frame(size);
                    let (row, _) = if fullscreen {
                        frame.overlay.as_ref().unwrap().cursor.unwrap()
                    } else {
                        frame.cursor.unwrap()
                    };
                    let rows = if fullscreen {
                        &frame.overlay.as_ref().unwrap().rows
                    } else {
                        &frame.live
                    };
                    assert!(rows[row as usize].contains("Callback URL"));
                    let Some(Prompt::Login(view)) = &mut drawn.app.prompt else {
                        panic!("the callback stays in the sign-in dialog");
                    };
                    let callback = "http://localhost:54321/auth/callback?code=example&state=sample";
                    view.paste(callback);
                    view.handle_key(KeyEvent::new(KeyCode::Enter, Modifiers::NONE));
                    assert!(matches!(
                        view.handle_key(KeyEvent::new(KeyCode::Enter, Modifiers::NONE)),
                        Effect::OauthPaste(url) if url == callback
                    ));
                } else {
                    drawn.app.apply(Update::Oauth {
                        attempt: 1_001,
                        event: OauthEvent::Done(Err(None)),
                    });
                    drawn.key(KeyCode::Esc);
                    assert!(!drawn.app.native_selection());
                }
                drawn.key(KeyCode::Esc);
                assert!(!drawn.app.native_selection());
                assert!(drawn.app.terminal_requests.is_empty());
            }
        }
    }
}

#[test]
pub(super) fn escape_commits_the_interrupt_after_the_answer_tail_and_before_stopped() {
    use crate::model::view::INTERRUPT_REASON;
    use crate::projection::Projection;
    use serde_json::json;

    for fullscreen in [false, true] {
        let mut drawn = Drawn::new((100, 40), None, true);
        drawn.app.fullscreen = fullscreen;
        let mut projection = Projection::default();
        let event: crate::wire::Event = serde_json::from_value(json!({
            "sequence": 1, "create_at": 1, "type": "step", "name": "text",
            "data": {"turn_id": "t1", "request_id": "r1", "delta": "Answer tail."}
        }))
        .unwrap();
        projection.apply("main", &event);
        projection.set_running(true);
        let publish = |drawn: &mut Drawn, projection: &Projection| {
            let mut snapshot = projection.snapshot();
            snapshot.session_id = "s1".into();
            snapshot.focus = "main".into();
            snapshot.history_complete = true;
            drawn.app.apply(Update::Snapshot(Box::new(snapshot)));
        };
        publish(&mut drawn, &projection);
        drawn.draw();
        drawn.key(KeyCode::Esc);
        drawn.key(KeyCode::Esc);
        assert_eq!(
            drawn.app.notice.as_ref().map(|(text, _)| text.as_str()),
            Some(t("Stopping"))
        );
        assert!(!drawn.transcript().contains(INTERRUPT_REASON));

        for value in [
            json!({
                "sequence": 2, "create_at": 2, "type": "step", "name": "model-output-end",
                "data": {"turn_id": "t1", "request_id": "r1", "status": "cancelled", "reason": INTERRUPT_REASON}
            }),
            json!({
                "sequence": 3, "create_at": 3, "type": "turn", "name": "end",
                "data": {"turn_id": "t1", "status": "cancelled", "reason": INTERRUPT_REASON}
            }),
        ] {
            projection.apply("main", &serde_json::from_value(value).unwrap());
        }
        projection.set_running(false);
        publish(&mut drawn, &projection);
        for (_, shown) in drawn.app.revealed.values_mut() {
            *shown = 0;
        }
        let (commits, _, _) = drawn.app.transcript(97);
        assert!(
            commits.is_empty(),
            "the answer is still revealing: {commits:?}"
        );

        let now = Instant::now();
        for (pace, shown) in drawn.app.revealed.values_mut() {
            *shown = pace.advance(now + Duration::from_secs(1), "Answer tail.".len(), true);
        }
        drawn.draw();
        drawn.draw();
        let text = drawn.transcript();
        let answer = text.find("Answer tail.").unwrap();
        let interrupt = text.find(INTERRUPT_REASON).unwrap();
        let stopped = text.find("stopped").unwrap();
        assert!(answer < interrupt && interrupt < stopped, "{text}");
        assert_eq!(text.matches(INTERRUPT_REASON).count(), 1, "{text}");

        let mut resumed = Drawn::new((100, 40), None, true);
        publish(&mut resumed, &projection);
        resumed.draw();
        let text = resumed.transcript();
        assert!(
            text.find("Answer tail.").unwrap() < text.find(INTERRUPT_REASON).unwrap(),
            "{text}"
        );
        assert!(
            text.find(INTERRUPT_REASON).unwrap() < text.find("stopped").unwrap(),
            "{text}"
        );
    }
}

#[test]
pub(super) fn an_unread_reply_points_to_its_line_in_both_tui_modes() {
    use crate::ui::render::panel::strip_escapes;

    for fullscreen in [false, true] {
        let mut drawn = Drawn::new((80, 24), None, true);
        drawn.app.fullscreen = fullscreen;
        let mut snapshot = ViewSnapshot {
            session_id: "s1".into(),
            history_complete: true,
            focus: "main".into(),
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
                    state: LineState::Waiting,
                    running: Some(false),
                    branch_point: Some(1),
                    cut: Some(crate::model::view::LineCut {
                        sequence: 1,
                        messages: 1,
                    }),
                },
            ],
            ..ViewSnapshot::default()
        };
        drawn
            .app
            .apply(Update::Snapshot(Box::new(snapshot.clone())));
        drawn.app.composer.set_draft("keep typing");
        snapshot.unread_lines.insert("b-7c".into());
        drawn
            .app
            .apply(Update::Snapshot(Box::new(snapshot.clone())));
        let frame = drawn.app.frame((80, 24));
        assert!(frame.live.join("\n").contains("Unread (1) · /lines"));
        assert_eq!(drawn.app.composer.text(), "keep typing");
        let narrow = drawn.app.frame((24, 24)).live.join("\n");
        assert!(narrow.contains("/lines (1)"), "{narrow}");
        let compact = drawn.app.frame((16, 24)).live.join("\n");
        assert!(compact.contains("/lines"), "{compact}");
        assert!(!compact.contains("/lines (1)"), "{compact}");

        drawn.app.run_command("lines", "");
        let frame = drawn.app.frame((80, 24));
        let rows = frame
            .overlay
            .as_ref()
            .map_or(&frame.live, |panel| &panel.rows);
        let lines = strip_escapes(&rows.join("\n"));
        assert!(lines.contains("* parser race"), "{lines}");
        assert!(lines.contains("Unread · after message 1"), "{lines}");
        let Some(Prompt::Lines(panel)) = &mut drawn.app.prompt else {
            panic!("/lines opens the line list");
        };
        assert!(matches!(
            panel.handle_key(KeyEvent::new(KeyCode::Enter, Modifiers::NONE)),
            Effect::FocusLine(line) if line == "b-7c"
        ));

        drawn.app.prompt = None;
        snapshot.focus = "b-7c".into();
        snapshot.unread_lines.clear();
        drawn.app.apply(Update::Snapshot(Box::new(snapshot)));
        assert!(
            !drawn
                .app
                .frame((80, 24))
                .live
                .join("\n")
                .contains("Unread (1) · /lines")
        );
    }
}

#[test]
pub(super) fn switching_lines_draws_each_transcript_under_its_boundary() {
    let mut drawn = Drawn::new((80, 40), None, true);
    drawn.show(&[("user-1", "main one")], "main", true);
    drawn.show(
        &[("user-2", "line one"), ("user-3", "line two")],
        "b-7c",
        true,
    );
    let text = drawn.transcript();
    assert_eq!(text.matches("line one").count(), 1, "{text}");
    assert_eq!(text.matches("line two").count(), 1, "{text}");
    assert!(text.contains("⑂ b-7c"), "the switch is marked: {text}");
    let line_switch = text.find("⑂ b-7c").unwrap();
    let main_one_after = text[line_switch..].matches("main one").count();
    assert_eq!(main_one_after, 0, "main's rows do not print on the line");
    drawn.show(&[("user-1", "main one")], "main", true);
    let text = drawn.transcript();
    assert!(text.contains("⑂ main"), "the return is marked: {text}");
    assert_eq!(text.matches("main one").count(), 2, "{text}");
    assert_eq!(text.matches("line one").count(), 1, "{text}");
}

#[test]
pub(super) fn a_failed_line_window_shows_its_error_and_returns_the_idle_poll() {
    for fullscreen in [false, true] {
        let mut drawn = Drawn::new((100, 40), None, true);
        drawn.app.fullscreen = fullscreen;
        drawn.show(&[], "main", true);
        drawn.show(&[], "b-7c", false);
        assert!(
            drawn.app.awaiting_window,
            "fullscreen={fullscreen}: the line is still loading"
        );
        assert_eq!(
            drawn.app.poll_interval(),
            FRAME_INTERVAL,
            "fullscreen={fullscreen}: a loading window asks for frames"
        );
        assert!(
            !drawn.transcript().contains("Branch history failed"),
            "fullscreen={fullscreen}: nothing is drawn while the window loads"
        );

        drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
            session_id: "s1".into(),
            focus: "b-7c".into(),
            window_error: Some("the daemon dropped the read".into()),
            ..ViewSnapshot::default()
        })));
        drawn.draw();

        let text = drawn.transcript();
        assert!(
            !drawn.app.awaiting_window,
            "fullscreen={fullscreen}: the failed window armed the view"
        );
        assert_eq!(
            drawn.app.poll_interval(),
            SESSION_POLL,
            "fullscreen={fullscreen}: a failed window waits at the idle poll"
        );
        assert!(
            text.contains("Branch history failed; reopen to retry"),
            "fullscreen={fullscreen}: the line names the failure and its retry: {text}"
        );
        assert!(
            text.contains("the daemon dropped the read"),
            "fullscreen={fullscreen}: the line carries the reason: {text}"
        );
        assert!(
            text.contains("⑂ b-7c"),
            "fullscreen={fullscreen}: the failure draws under the line's boundary: {text}"
        );
    }
}

#[test]
pub(super) fn reopening_a_failed_line_rearms_its_window() {
    let mut drawn = Drawn::new((80, 40), None, true);
    drawn.app.fullscreen = true;
    let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    drawn.app.host = Box::new(Recorder(sent.clone()));
    drawn.show(&[], "main", true);
    drawn.show(&[], "b-7c", false);
    drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        focus: "b-7c".into(),
        window_error: Some("the daemon dropped the read".into()),
        ..ViewSnapshot::default()
    })));
    drawn.draw();
    assert!(
        !drawn.app.awaiting_window,
        "the failed window settled the view"
    );

    drawn.app.run_command("tasks", "");
    assert!(
        matches!(drawn.app.prompt, Some(Prompt::Tasks(_))),
        "/tasks opens on the failed line"
    );
    assert!(
        sent.borrow()
            .iter()
            .any(|command| matches!(command, Command::TaskHistory { .. })),
        "reopening the panel retries the line's window"
    );

    drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        focus: "b-7c".into(),
        ..ViewSnapshot::default()
    })));
    drawn.draw();
    assert!(
        drawn.app.awaiting_window,
        "the retry loads the same line again instead of staying failed"
    );
    assert_eq!(
        drawn.app.poll_interval(),
        FRAME_INTERVAL,
        "a loading window asks for frames"
    );
    assert!(
        !drawn.transcript().contains("Branch history failed"),
        "the retry clears the failure from the line"
    );

    let mut rows = older_rows(30);
    rows.extend(window_rows(HISTORY_WINDOW));
    drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        focus: "b-7c".into(),
        rows,
        history_complete: true,
        earlier: Earlier::Unread,
        ..ViewSnapshot::default()
    })));
    drawn.draw();
    assert!(
        !drawn.app.awaiting_window,
        "the retried page armed the view"
    );
    assert_eq!(
        drawn.app.poll_interval(),
        SESSION_POLL,
        "the loaded window waits at the idle poll"
    );
    assert_eq!(
        drawn.app.window_floor, 30,
        "the page is laid out over the newest window"
    );
    assert_eq!(
        drawn.app.history_floor, 30,
        "the retried page starts at the same floor"
    );
    assert_eq!(
        drawn.app.window_messages, HISTORY_WINDOW,
        "the window counts its visible messages"
    );
    assert!(
        drawn
            .app
            .history
            .iter()
            .any(|block| matches!(block, Block::LoadMore(30))),
        "the older history is left to the load-more row"
    );
}

#[test]
pub(super) fn the_scrollback_composer_names_the_shown_line() {
    let mut drawn = Drawn::new((80, 40), None, true);
    drawn.show(&[("user-1", "main one")], "main", true);
    drawn.show(&[("user-2", "line one")], "b-7c", true);
    let rows = drawn.emu.rows_text();
    let border = rows
        .iter()
        .rev()
        .find(|row| row.contains('╰'))
        .expect("the composer's bottom border");
    assert!(border.contains("⑂ b-7c"), "{border}");
    let text = drawn.transcript();
    let boundary = text
        .rfind("──── ⑂ b-7c ────")
        .expect("the switch's boundary row");
    let replay = text.rfind("line one").expect("the line's row");
    assert!(boundary < replay, "{text}");
}

#[test]
pub(super) fn a_line_switch_is_no_result_and_every_running_line_counts() {
    let mut drawn = Drawn::new((80, 40), None, true);
    drawn.app.notify = true;
    drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        running: true,
        focus: "main".into(),
        ..ViewSnapshot::default()
    })));
    drawn.app.notifications.clear();
    drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        focus: "b-7c".into(),
        lines: vec![crate::model::view::LineView {
            id: "main".into(),
            parent: None,
            title: None,
            purpose: String::new(),
            state: LineState::Main,
            running: Some(true),
            branch_point: None,
            cut: None,
        }],
        ..ViewSnapshot::default()
    })));
    assert!(
        !drawn
            .app
            .notifications
            .iter()
            .any(|event| matches!(event, crate::ui::notify::Event::Complete)),
        "{:?}",
        drawn.app.notifications
    );
    assert_eq!(drawn.app.busy_reason(), Some(ExitReason::AgentRunning));
    drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        focus: "b-7c".into(),
        lines: vec![
            crate::model::view::LineView {
                id: "main".into(),
                parent: None,
                title: None,
                purpose: String::new(),
                state: LineState::Main,
                running: Some(false),
                branch_point: None,
                cut: None,
            },
            crate::model::view::LineView {
                id: "b-91".into(),
                parent: Some("main".into()),
                title: None,
                purpose: "review".into(),
                state: LineState::Working,
                running: Some(true),
                branch_point: Some(1),
                cut: Some(crate::model::view::LineCut {
                    sequence: 1,
                    messages: 0,
                }),
            },
        ],
        ..ViewSnapshot::default()
    })));
    assert_eq!(drawn.app.busy_reason(), Some(ExitReason::AgentRunning));
}

#[test]
pub(super) fn a_notification_reaches_the_terminal_through_the_write_path_it_takes() {
    use crate::model::view::ApprovalView;
    use crate::ui::notify::{Event as Notification, Multiplexer, Terminal as NotifyTerminal};

    let approval = |request: &str| {
        Update::Snapshot(Box::new(ViewSnapshot {
            session_id: "s1".into(),
            approvals: vec![ApprovalView {
                member: None,
                request_id: request.into(),
                branch_id: "main".into(),
                reason: "shell command".into(),
                tool_name: "exec".into(),
                tool_input: serde_json::Value::Null,
                env: None,
                grant: None,
                always: None,
            }],
            ..ViewSnapshot::default()
        }))
    };
    let terminal = |multiplexer, term_program: &str, term: &str| NotifyTerminal {
        multiplexer,
        term_program: term_program.into(),
        term: term.into(),
        ..NotifyTerminal::default()
    };
    let mut drawn = Drawn::new((80, 24), None, true);
    drawn.app.notify = true;
    let cases = [
        (
            terminal(Multiplexer::Tmux, "iTerm.app", "tmux-256color"),
            "\x1bPtmux;\x1b\x1b]9;DIM: Permission needed: exec\x07\x1b\\\x07",
            "tmux: the wrapped form and a bare BEL after it",
        ),
        (
            terminal(Multiplexer::Screen, "iTerm.app", "screen-256color"),
            "\x1b]9;DIM: Permission needed: exec\x07\x07",
            "screen with a BEL-terminated form: the form as it is, then a BEL",
        ),
        (
            terminal(Multiplexer::Screen, "", "xterm-kitty"),
            "\x07",
            "screen with kitty's ST-terminated form: the bell alone",
        ),
        (
            terminal(Multiplexer::None, "iTerm.app", "xterm-256color"),
            "\x1b]9;DIM: Permission needed: exec\x07",
            "no multiplexer: the form alone",
        ),
    ];
    for (index, (terminal, expected, what)) in cases.into_iter().enumerate() {
        drawn.app.apply(approval(&format!("approval-{index}")));
        assert_eq!(
            drawn.app.notifications,
            vec![Notification::Permission("exec".into())],
            "{what}"
        );
        let mut written = String::new();
        write_notifications(&mut drawn.app.notifications, &terminal, |bytes| {
            written.push_str(std::str::from_utf8(bytes).expect("the form is text"));
            Ok(())
        })
        .unwrap();
        assert_eq!(written, expected, "{what}");
        assert_eq!(
            drawn.app.notifications,
            Vec::<Notification>::new(),
            "{what}: sent once"
        );
        write_notifications(&mut drawn.app.notifications, &terminal, |bytes| {
            panic!("nothing is owed after the write: {bytes:?}")
        })
        .unwrap();
    }

    let snapshot = |tasks| {
        Update::Snapshot(Box::new(ViewSnapshot {
            session_id: "s1".into(),
            tasks,
            ..ViewSnapshot::default()
        }))
    };
    let task = background_task("t1", "cargo build");
    drawn.app.apply(snapshot(vec![task.clone()]));
    drawn
        .app
        .apply(snapshot(vec![finished(task, TaskOutcome::Completed)]));
    let mut written = String::new();
    write_notifications(
        &mut drawn.app.notifications,
        &terminal(Multiplexer::Tmux, "iTerm.app", "tmux-256color"),
        |bytes| {
            written.push_str(std::str::from_utf8(bytes).expect("the form is text"));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(
        written, "\x1bPtmux;\x1b\x1b]9;DIM: Background task finished: cargo build\x07\x1b\\\x07",
        "a background end: the wrapped form and a bare BEL after it"
    );
}

#[test]
pub(super) fn a_long_edit_approval_fits_an_80x24_frame_and_reaches_its_last_entry() {
    use crate::model::view::ApprovalView;

    let size = (80, 24);
    let edits: Vec<_> = (1..=30)
        .map(|n| serde_json::json!({"oldText": format!("old {n}"), "newText": format!("new {n}")}))
        .collect();
    for fullscreen in [false, true] {
        let mut drawn = Drawn::new(size, None, true);
        drawn.app.fullscreen = fullscreen;
        drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
            session_id: "s1".into(),
            approvals: vec![ApprovalView {
                member: None,
                request_id: "approval-1".into(),
                branch_id: "main".into(),
                reason: "source: tool_rule".into(),
                tool_name: "edit".into(),
                tool_input: serde_json::json!({"path": "src/lib.rs", "edits": edits}),
                env: None,
                grant: None,
                always: None,
            }],
            ..ViewSnapshot::default()
        })));
        let screen_text = |drawn: &mut Drawn| -> String {
            if fullscreen {
                let frame = drawn.app.frame(size);
                let mut full = FullScreen::new(size, true);
                let bytes = full.render(&frame, size, &drawn.app.palette, &drawn.app);
                let mut emu = crate::ui::render::testterm::Emu::new(80, 24);
                emu.feed(&bytes);
                emu.rows_text().join("\n")
            } else {
                drawn.draw();
                drawn.emu.rows_text().join("\n")
            }
        };
        let first = screen_text(&mut drawn);
        for shown in [
            "# source: tool_rule",
            "$ edit 30 replacements in src/lib.rs",
            "1 · old 1 → new 1",
            "Allow once",
        ] {
            assert!(first.contains(shown), "{fullscreen}: {shown:?} in {first}");
        }
        for _ in 0..30 {
            let _ = drawn
                .app
                .handle(InputEvent::Key(crate::ui::terminal::KeyEvent::new(
                    KeyCode::Down,
                    Modifiers::NONE,
                )));
        }
        let last = screen_text(&mut drawn);
        for shown in ["30 · old 30 → new 30", "# source: tool_rule", "Allow once"] {
            assert!(
                last.contains(shown),
                "{fullscreen}: after scrolling, {shown:?} in {last}"
            );
        }
    }
}

#[test]
pub(super) fn the_window_topic_stays_mains_message_while_a_line_is_shown() {
    let mut drawn = Drawn::new((80, 40), None, true);
    drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        rows: vec![std::sync::Arc::new(ViewRow {
            failure: None,
            reportable: false,
            review: None,
            row_id: "r1".into(),
            branch_id: None,
            provisional_id: None,
            kind: RowKind::UserMessage,
            text: "line work".into(),
            text_revision: 0,
            display: None,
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
            cut: None,
            line: None,
            parent_row: None,
            compaction: None,
        })],
        focus: "b-7c".into(),
        main_topic: Some("fix the login bug".into()),
        ..ViewSnapshot::default()
    })));
    assert_eq!(drawn.app.topic().as_deref(), Some("fix the login bug"));
}

#[test]
pub(super) fn a_line_shows_its_own_rows_after_a_long_main_history() {
    let mut drawn = Drawn::new((80, 40), None, true);
    drawn
        .app
        .switch_session("s1".into(), crate::model::session::SwitchKind::Resumed);
    let main: Vec<(String, String)> = (0..120)
        .map(|n| (format!("m{n}"), format!("main row {n}")))
        .collect();
    let main: Vec<(&str, &str)> = main
        .iter()
        .map(|(id, text)| (id.as_str(), text.as_str()))
        .collect();
    drawn.show(&main, "main", true);
    let text = drawn.transcript();
    assert!(!text.contains("main row 19"), "{text}");
    assert!(text.contains("main row 20"), "{text}");
    drawn.show(
        &[
            ("l1", "line first"),
            ("l2", "line second"),
            ("l3", "line third"),
        ],
        "b-7c",
        true,
    );
    let text = drawn.transcript();
    for row in ["line first", "line second", "line third"] {
        assert!(text.contains(row), "{row} is drawn: {text}");
    }
}

#[test]
pub(super) fn the_palette_lists_enabled_unshadowed_skills() {
    use crate::model::session::Entry;
    let key = |code| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, Modifiers::NONE));
    let (mut app, sent, _home) = session_with_queue(false, &[]);
    let entry = |name: &str, enabled: bool, shadowed_by: Option<&str>| Entry {
        id: format!("user:{name}"),
        source: Some("user".into()),
        name: name.into(),
        description: format!("About {name}"),
        file_path: format!("/home/.agents/skills/{name}/SKILL.md"),
        enabled,
        shadowed_by: shadowed_by.map(str::to_owned),
        user_invocable: true,
    };
    app.apply(Update::Skills(vec![
        entry("commit", true, None),
        entry("deploy", false, None),
        entry("shadowed", true, Some("user:shadowed")),
        entry("two words", true, None),
        entry("trailing.", true, None),
        Entry {
            user_invocable: false,
            ..entry("model-only", true, None)
        },
    ]));
    typed(&mut app, "/comm");
    assert!(matches!(app.handle(key(KeyCode::Tab)), Outcome::Continue));
    assert_eq!(app.composer.text(), "/skill:commit ");
    assert!(
        sent.borrow().is_empty(),
        "the token is a draft, not a message"
    );
    app.composer.clear();
    typed(&mut app, "/dep");
    app.handle(key(KeyCode::Tab));
    assert_eq!(
        app.composer.text(),
        "/dep",
        "a disabled Skill is not offered"
    );
    app.composer.clear();
    typed(&mut app, "/sha");
    app.handle(key(KeyCode::Tab));
    assert_eq!(
        app.composer.text(),
        "/sha",
        "a shadowed Skill is not offered"
    );
    app.composer.clear();
    typed(&mut app, "/two");
    app.handle(key(KeyCode::Tab));
    assert_eq!(
        app.composer.text(),
        "/two",
        "a name the token cannot carry is not offered"
    );
    app.composer.clear();
    typed(&mut app, "/trailing.");
    assert!(
        app.composer.palette_rows().is_empty(),
        "a name ending with a full stop is not offered"
    );
    app.composer.clear();
    typed(&mut app, "/skill:model");
    assert!(
        app.composer.palette_rows().is_empty(),
        "a Skill the operator may not invoke is not offered"
    );
}

#[test]
pub(super) fn a_skill_token_narrows_the_palette_and_sends_as_a_message() {
    use crate::model::session::Entry;
    let key = |code| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, Modifiers::NONE));
    let (mut app, sent, _home) = session_with_queue(false, &[]);
    let entry = |name: &str| Entry {
        id: format!("user:{name}"),
        source: Some("user".into()),
        name: name.into(),
        description: format!("About {name}"),
        file_path: format!("/home/.agents/skills/{name}/SKILL.md"),
        enabled: true,
        shadowed_by: None,
        user_invocable: true,
    };
    app.apply(Update::Skills(vec![entry("commit"), entry("deploy")]));

    typed(&mut app, "/skill:");
    let rows: Vec<_> = app
        .composer
        .palette_rows()
        .into_iter()
        .map(|row| row.label)
        .collect();
    assert_eq!(
        rows,
        ["/skill:commit", "/skill:deploy"],
        "the namespace leaves the commands out"
    );

    typed(&mut app, "de");
    let rows: Vec<_> = app
        .composer
        .palette_rows()
        .into_iter()
        .map(|row| row.label)
        .collect();
    assert_eq!(rows, ["/skill:deploy"], "the name narrows it");

    app.composer.clear();
    for ch in "/skill:commit fix the parser".chars() {
        app.handle(key(KeyCode::Char(ch)));
    }
    assert!(matches!(app.handle(key(KeyCode::Enter)), Outcome::Continue));
    assert_eq!(app.composer.text(), "");
    assert!(
        matches!(
            sent.borrow().as_slice(),
            [Command::Submit { text, .. }] if text == "/skill:commit fix the parser"
        ),
        "the draft is a message, never a command"
    );
}

#[test]
pub(super) fn a_filled_skill_draws_its_reference_in_both_modes() {
    use crate::model::session::Entry;
    for fullscreen in [false, true] {
        let mut drawn = Drawn::new((100, 30), None, false);
        drawn.app.fullscreen = fullscreen;
        drawn.app.apply(Update::Skills(vec![Entry {
            id: "user:status".into(),
            source: Some("user".into()),
            name: "status".into(),
            description: "Show the status".into(),
            file_path: "/home/.agents/skills/status/SKILL.md".into(),
            enabled: true,
            shadowed_by: None,
            user_invocable: true,
        }]));
        drawn.app.composer.clear();
        for ch in "/stat".chars() {
            drawn.key(KeyCode::Char(ch));
        }
        drawn.key(KeyCode::Tab);

        let screen = drawn.emu.rows_text().join("\n");
        assert!(
            screen.contains("/skill:status"),
            "the input draws the reference in fullscreen={fullscreen}: {screen}"
        );
        assert_eq!(
            drawn.app.composer.text(),
            "/skill:status ",
            "the draft still holds the canonical token in fullscreen={fullscreen}"
        );
    }
}

pub(super) fn resume_asks(drawn: &mut Drawn, count: usize) {
    drawn
        .app
        .switch_session("s1".into(), crate::model::session::SwitchKind::Resumed);
    let rows = (0..count)
        .map(|n| {
            std::sync::Arc::new(ViewRow {
                failure: None,
                reportable: false,
                review: None,
                row_id: format!("u{n}"),
                branch_id: None,
                provisional_id: None,
                kind: RowKind::UserMessage,
                text: format!("ask {n}"),
                text_revision: 0,
                display: None,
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
            })
        })
        .collect();
    drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        rows,
        focus: "main".into(),
        history_complete: true,
        ..ViewSnapshot::default()
    })));
    drawn.draw();
}

pub(super) fn message(pending: bool) -> std::sync::Arc<ViewRow> {
    std::sync::Arc::new(ViewRow {
        failure: None,
        reportable: false,
        review: None,
        display: None,
        row_id: "u1".into(),
        branch_id: None,
        provisional_id: None,
        kind: RowKind::UserMessage,
        text: "find the leak".into(),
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
        pending,
        parked: false,
        result_text: None,
        result_is_error: false,
        diff: None,
        exit_code: None,
        member: None,
        cut: None,
        line: None,
        parent_row: None,
        compaction: None,
    })
}

pub(super) fn stopped() -> std::sync::Arc<ViewRow> {
    std::sync::Arc::new(ViewRow {
        failure: None,
        reportable: false,
        review: None,
        display: None,
        row_id: "stopped-1".into(),
        branch_id: None,
        provisional_id: None,
        kind: RowKind::Status,
        text: "stopped".into(),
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
        cut: None,
        line: None,
        parent_row: None,
        compaction: None,
    })
}

pub(super) fn hook() -> std::sync::Arc<ViewRow> {
    let mut row = (*message(false)).clone();
    row.row_id = "hook-1".into();
    row.kind = RowKind::HookContext;
    row.text = "read src/parser.rs".into();
    row.pending = false;
    row.cut = None;
    row.parent_row = Some("u1".into());
    std::sync::Arc::new(row)
}

pub(super) fn show(drawn: &mut Drawn, rows: Vec<std::sync::Arc<ViewRow>>) {
    drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        rows,
        focus: "main".into(),
        history_complete: true,
        ..ViewSnapshot::default()
    })));
    drawn.draw();
}

pub(super) fn attached() -> Drawn {
    let mut drawn = Drawn::new((80, 40), None, true);
    drawn
        .app
        .switch_session("s1".into(), crate::model::session::SwitchKind::Resumed);
    drawn
}

#[test]
pub(super) fn ctrl_o_expands_and_collapses_tools_and_thinking_without_changing_settings() {
    use crate::ui::render::panel::strip_escapes;

    let tool = |title: Option<&str>| {
        let mut row = (*message(false)).clone();
        row.row_id = "tool-1".into();
        row.kind = RowKind::ToolCall;
        row.text.clear();
        row.call_id = Some("call-1".into());
        row.batch = Some("request-1".into());
        row.tool_name = Some("exec".into());
        row.tool_input = Some(match title {
            Some(title) => serde_json::json!({"command": "echo run", "title": title}),
            None => serde_json::json!({"command": "echo run"}),
        });
        row.result_text = Some("command output".into());
        std::sync::Arc::new(row)
    };
    let thought = || {
        let mut row = (*message(false)).clone();
        row.row_id = "thought-1".into();
        row.kind = RowKind::Thinking;
        row.text = "Full private reasoning body".into();
        row.display = Some("Short excerpt".into());
        row.elapsed_ms = Some(2000);
        std::sync::Arc::new(row)
    };
    let text = |app: &mut App, cols: usize| {
        let frame = app.frame((cols as u16, 40));
        let rows = (0..app.len()).flat_map(|index| app.rows(index, cols));
        strip_escapes(&rows.chain(frame.live).collect::<Vec<_>>().join("\n"))
    };
    let ctrl_o = |app: &mut App| {
        let _ = app.handle(InputEvent::Key(crate::ui::terminal::KeyEvent::new(
            KeyCode::Char('o'),
            Modifiers::CTRL,
        )));
    };

    for fullscreen in [false, true] {
        let mut drawn = attached();
        drawn.app.fullscreen = fullscreen;
        show(&mut drawn, vec![thought(), tool(Some("Run the tests"))]);
        let collapsed = text(&mut drawn.app, 100);
        assert!(collapsed.contains("Run the tests"), "{collapsed}");
        assert!(collapsed.contains("Short excerpt"), "{collapsed}");
        assert!(!collapsed.contains("echo run"), "{collapsed}");
        assert!(
            !collapsed.contains("Full private reasoning body"),
            "{collapsed}"
        );
        let tool_setting = drawn.app.tool_detail;
        let thinking_setting = drawn.app.thinking_detail;
        let scope = drawn.app.tool_scope();
        drawn.app.tool_choices.insert(
            scope.clone(),
            std::collections::HashMap::from([(String::new(), false)]),
        );
        drawn.app.thinking_choices.insert(
            scope,
            std::collections::HashMap::from([(String::new(), false)]),
        );
        drawn.app.member_choices.insert(String::new(), false);
        drawn.app.member_expansions.insert(String::new(), false);

        ctrl_o(&mut drawn.app);
        drawn.draw();
        let expanded = text(&mut drawn.app, 100);
        assert!(expanded.contains("echo run"), "{expanded}");
        assert!(
            expanded.contains("Full private reasoning body"),
            "{expanded}"
        );
        assert_eq!(
            drawn.app.tool_detail, tool_setting,
            "Ctrl+O writes no setting"
        );
        assert_eq!(drawn.app.thinking_detail, thinking_setting);
        assert_eq!(drawn.app.expand_all, Some(Detail::Expanded));
        assert!(
            drawn.app.tool_choices.is_empty(),
            "one-key expand forgets lone nodes"
        );
        assert!(drawn.app.thinking_choices.is_empty());
        assert!(drawn.app.member_choices.is_empty());
        assert!(drawn.app.member_expansions.is_empty());

        ctrl_o(&mut drawn.app);
        drawn.draw();
        let collapsed_again = text(&mut drawn.app, 100);
        assert!(!collapsed_again.contains("echo run"), "{collapsed_again}");
        assert!(!collapsed_again.contains("Full private reasoning body"));
        assert_eq!(drawn.app.expand_all, Some(Detail::Collapsed));
    }
}

#[test]
pub(super) fn ctrl_o_does_nothing_while_the_palette_is_open_or_a_draft_is_being_edited() {
    let mut drawn = attached();
    show(
        &mut drawn,
        vec![{
            let mut row = (*message(false)).clone();
            row.row_id = "tool-1".into();
            row.kind = RowKind::ToolCall;
            row.text.clear();
            row.call_id = Some("call-1".into());
            row.batch = Some("request-1".into());
            row.tool_name = Some("exec".into());
            row.tool_input = Some(serde_json::json!({"command": "echo run"}));
            row.result_text = Some("command output".into());
            std::sync::Arc::new(row)
        }],
    );
    press(&mut drawn.app, KeyCode::Char('/'));
    assert!(drawn.app.composer.palette_open());
    let _ = drawn
        .app
        .handle(InputEvent::Key(crate::ui::terminal::KeyEvent::new(
            KeyCode::Char('o'),
            Modifiers::CTRL,
        )));
    assert!(drawn.app.composer.palette_open(), "the palette stays open");
    assert_eq!(
        drawn.app.expand_all, None,
        "Ctrl+O does nothing in the palette"
    );

    let mut drafted = attached();
    typed(&mut drafted.app, "keep the draft");
    let before = drafted.app.composer.text().to_owned();
    let _ = drafted
        .app
        .handle(InputEvent::Key(crate::ui::terminal::KeyEvent::new(
            KeyCode::Char('o'),
            Modifiers::CTRL,
        )));
    assert_eq!(
        drafted.app.composer.text(),
        before,
        "the draft is untouched"
    );
    assert_eq!(drafted.app.expand_all, Some(Detail::Expanded));
}

#[test]
pub(super) fn ctrl_o_reaches_running_and_settled_tool_groups() {
    use crate::ui::render::panel::strip_escapes;

    let tool = |pending: bool| {
        let mut row = (*message(false)).clone();
        row.row_id = "tool-1".into();
        row.kind = RowKind::ToolCall;
        row.text.clear();
        row.batch = Some("request-1".into());
        row.call_id = Some("call-1".into());
        row.tool_name = Some("exec".into());
        row.tool_input = Some(serde_json::json!({
            "command": "echo run",
            "title": "Run the tests",
        }));
        row.pending = pending;
        row.result_text = (!pending).then(|| "command output".into());
        std::sync::Arc::new(row)
    };
    let screen = |app: &mut App, cols: usize| {
        let frame = app.frame((cols as u16, 40));
        let rows = (0..app.len()).flat_map(|index| app.rows(index, cols));
        strip_escapes(&rows.chain(frame.live).collect::<Vec<_>>().join("\n"))
    };
    let ctrl_o = |app: &mut App| {
        let _ = app.handle(InputEvent::Key(crate::ui::terminal::KeyEvent::new(
            KeyCode::Char('o'),
            Modifiers::CTRL,
        )));
    };
    let live = |drawn: &mut Drawn, rows: Vec<std::sync::Arc<ViewRow>>| {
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

    for fullscreen in [false, true] {
        let mut drawn = attached();
        drawn.app.fullscreen = fullscreen;
        drawn.app.tool_detail = Detail::Collapsed;
        drawn.app.thinking_detail = Detail::Collapsed;
        drawn.app.expand_all = None;

        live(&mut drawn, vec![tool(true)]);
        let running = screen(&mut drawn.app, 100);
        assert!(running.contains("Run the tests"), "{running}");
        assert!(!running.contains("echo run"), "{running}");

        ctrl_o(&mut drawn.app);
        drawn.draw();
        let expanded = screen(&mut drawn.app, 100);
        assert!(expanded.contains("echo run"), "{expanded}");

        show(&mut drawn, vec![tool(false)]);
        let settled = screen(&mut drawn.app, 100);
        assert!(settled.contains("echo run"), "{settled}");

        ctrl_o(&mut drawn.app);
        drawn.draw();
        let collapsed = screen(&mut drawn.app, 100);
        assert!(!collapsed.contains("echo run"), "{collapsed}");
    }
}

#[test]
pub(super) fn ctrl_o_fetches_missing_tool_origins_for_restored_groups() {
    let mut drawn = attached();
    drawn.app.tool_detail = Detail::Collapsed;
    drawn.app.thinking_detail = Detail::Collapsed;
    let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    drawn.app.host = Box::new(Recorder(sent.clone()));
    let mut row = (*message(false)).clone();
    row.row_id = "tool-1".into();
    row.kind = RowKind::ToolCall;
    row.text.clear();
    row.call_id = Some("call-1".into());
    row.batch = Some("request-1".into());
    row.tool_name = None;
    row.tool_input = None;
    row.result_text = Some("command output".into());
    show(&mut drawn, vec![std::sync::Arc::new(row)]);
    assert!(
        sent.borrow().is_empty(),
        "collapsed restored groups do not fetch origins: {} commands",
        sent.borrow().len()
    );
    let _ = drawn
        .app
        .handle(InputEvent::Key(crate::ui::terminal::KeyEvent::new(
            KeyCode::Char('o'),
            Modifiers::CTRL,
        )));
    assert!(
        matches!(sent.borrow().as_slice(), [Command::ToolOrigin {
            request_id, call_id, ..
        }] if request_id == "request-1" && call_id == "call-1"),
        "Ctrl+O fetches origins for restored groups: {} commands",
        sent.borrow().len()
    );
}

#[test]
pub(super) fn ctrl_o_reaches_side_panel_thoughts() {
    use crate::ui::render::panel::strip_escapes;

    let mut thought = (*message(false)).clone();
    thought.row_id = "side-thought".into();
    thought.kind = RowKind::Thinking;
    thought.text = "side private reasoning".into();
    thought.display = Some("side excerpt".into());
    thought.elapsed_ms = Some(1200);
    let mut drawn = attached();
    drawn.app.tool_detail = Detail::Collapsed;
    drawn.app.thinking_detail = Detail::Collapsed;
    drawn.app.expand_all = None;
    drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        focus: "main".into(),
        side: Some(SideLine {
            id: "side".into(),
            title: None,
            purpose: "inspect".into(),
            state: LineState::Working,
            rows: vec![std::sync::Arc::new(thought)],
        }),
        ..ViewSnapshot::default()
    })));
    drawn.draw();
    let screen = |drawn: &mut Drawn| {
        let frame = drawn.app.frame(drawn.size);
        strip_escapes(&frame.live.join("\n"))
    };
    let ctrl_o = |app: &mut App| {
        let _ = app.handle(InputEvent::Key(crate::ui::terminal::KeyEvent::new(
            KeyCode::Char('o'),
            Modifiers::CTRL,
        )));
    };

    let collapsed = screen(&mut drawn);
    assert!(collapsed.contains("side excerpt"), "{collapsed}");
    assert!(!collapsed.contains("side private reasoning"), "{collapsed}");

    ctrl_o(&mut drawn.app);
    drawn.draw();
    let expanded = screen(&mut drawn);
    assert!(expanded.contains("side private reasoning"), "{expanded}");

    ctrl_o(&mut drawn.app);
    drawn.draw();
    let collapsed = screen(&mut drawn);
    assert!(!collapsed.contains("side private reasoning"), "{collapsed}");
}

#[test]
pub(super) fn changing_a_detail_setting_after_ctrl_o_redraws_both_kinds_per_saved_settings() {
    use crate::ui::render::panel::strip_escapes;

    let tool = || {
        let mut row = (*message(false)).clone();
        row.row_id = "tool-1".into();
        row.kind = RowKind::ToolCall;
        row.text.clear();
        row.call_id = Some("call-1".into());
        row.batch = Some("request-1".into());
        row.tool_name = Some("exec".into());
        row.tool_input = Some(serde_json::json!({"command": "echo run"}));
        row.result_text = Some("command output".into());
        std::sync::Arc::new(row)
    };
    let thought = || {
        let mut row = (*message(false)).clone();
        row.row_id = "thought-1".into();
        row.kind = RowKind::Thinking;
        row.text = "Full private reasoning body".into();
        row.display = Some("Short excerpt".into());
        row.elapsed_ms = Some(2000);
        std::sync::Arc::new(row)
    };
    let text = |app: &mut App, cols: usize| {
        let frame = app.frame((cols as u16, 40));
        let rows = (0..app.len()).flat_map(|index| app.rows(index, cols));
        strip_escapes(&rows.chain(frame.live).collect::<Vec<_>>().join("\n"))
    };
    let ctrl_o = |app: &mut App| {
        let _ = app.handle(InputEvent::Key(crate::ui::terminal::KeyEvent::new(
            KeyCode::Char('o'),
            Modifiers::CTRL,
        )));
    };
    let flip_thinking = |app: &mut App| {
        app.open_settings(Setting::ThinkingDetails);
        press(app, KeyCode::Char(' '));
        press(app, KeyCode::Esc);
    };
    let flip_tool = |app: &mut App| {
        app.open_settings(Setting::ToolDetails);
        press(app, KeyCode::Char(' '));
        press(app, KeyCode::Char(' '));
        press(app, KeyCode::Esc);
    };

    let mut drawn = attached();
    drawn.app.tool_detail = Detail::Collapsed;
    drawn.app.thinking_detail = Detail::Collapsed;
    show(&mut drawn, vec![thought(), tool()]);
    ctrl_o(&mut drawn.app);
    drawn.draw();
    assert_eq!(drawn.app.expand_all, Some(Detail::Expanded));

    flip_thinking(&mut drawn.app);
    drawn.draw();
    assert_eq!(drawn.app.expand_all, None);
    assert_eq!(drawn.app.thinking_detail, Detail::Expanded);
    let after_thinking = text(&mut drawn.app, 100);
    assert!(
        after_thinking.contains("Full private reasoning body"),
        "{after_thinking}"
    );
    assert!(
        !after_thinking.contains("echo run"),
        "tool groups follow the saved tool setting: {after_thinking}"
    );

    let mut drawn = attached();
    drawn.app.tool_detail = Detail::Collapsed;
    drawn.app.thinking_detail = Detail::Collapsed;
    show(&mut drawn, vec![thought(), tool()]);
    ctrl_o(&mut drawn.app);
    drawn.draw();

    flip_tool(&mut drawn.app);
    drawn.draw();
    assert_eq!(drawn.app.expand_all, None);
    assert_eq!(drawn.app.tool_detail, Detail::Expanded);
    let after_tool = text(&mut drawn.app, 100);
    assert!(after_tool.contains("echo run"), "{after_tool}");
    assert!(
        !after_tool.contains("Full private reasoning body"),
        "thinking blocks follow the saved thinking setting: {after_tool}"
    );
}

#[test]
pub(super) fn switching_sessions_resets_expand_all_and_member_choices_but_keeps_other_sessions() {
    let ctrl_o = |app: &mut App| {
        let _ = app.handle(InputEvent::Key(crate::ui::terminal::KeyEvent::new(
            KeyCode::Char('o'),
            Modifiers::CTRL,
        )));
    };

    let mut drawn = attached();
    drawn.app.tool_detail = Detail::Collapsed;
    drawn.app.thinking_detail = Detail::Collapsed;
    let own = drawn.app.tool_scope();
    let other = ("s2".to_owned(), "main".to_owned());
    drawn.app.tool_choices.insert(
        own.clone(),
        std::collections::HashMap::from([("group:own".to_owned(), true)]),
    );
    drawn.app.tool_choices.insert(
        other.clone(),
        std::collections::HashMap::from([("group:other".to_owned(), true)]),
    );
    show(
        &mut drawn,
        vec![std::sync::Arc::new((*message(false)).clone())],
    );
    ctrl_o(&mut drawn.app);
    drawn.draw();
    assert_eq!(drawn.app.expand_all, Some(Detail::Expanded));
    assert!(
        !drawn.app.tool_choices.contains_key(&own),
        "Ctrl+O clears the choices of the current session"
    );
    assert!(
        drawn.app.tool_choices.contains_key(&other),
        "Ctrl+O keeps another session's choices"
    );
    drawn.app.member_choices.insert("member-1".into(), true);
    drawn.app.member_expansions.insert("member-2".into(), false);

    drawn.app.switch_session("s2".into(), SwitchKind::Resumed);
    assert_eq!(
        drawn.app.expand_all, None,
        "expand-all does not survive a session switch"
    );
    assert!(
        drawn.app.member_choices.is_empty(),
        "member choices do not survive a session switch"
    );
    assert!(
        drawn.app.member_expansions.is_empty(),
        "member expansions do not survive a session switch"
    );
}

#[test]
pub(super) fn thinking_excerpts_coalesce_in_both_modes_and_settle_without_a_sliding_tail() {
    use crate::ui::render::panel::strip_escapes;

    for fullscreen in [false, true] {
        for cols in [100, 60, 40, 32] {
            let mut drawn = attached();
            drawn.size = (cols, 40);
            drawn.app.fullscreen = fullscreen;
            let mut thought = (*message(false)).clone();
            thought.row_id = "thought-preview".into();
            thought.kind = RowKind::Thinking;
            thought.streaming = true;
            thought.text = "Read the callers. Still checking".into();
            thought.display = Some("Read the callers.".into());
            show(&mut drawn, vec![std::sync::Arc::new(thought.clone())]);
            let frame = drawn.app.frame(drawn.size);
            let visible = strip_escapes(&frame.live.join("\n"));
            assert!(visible.contains("Thinking… · Read"), "{visible}");
            assert!(!visible.contains("Still checking"), "{visible}");
            thought.row_id = "thought-durable".into();
            thought.provisional_id = Some("thought-preview".into());
            thought.display = Some("Check the owner.".into());
            thought
                .text
                .push_str(". Check the owner. Another unfinished tail");
            show(&mut drawn, vec![std::sync::Arc::new(thought.clone())]);
            let frame = drawn.app.frame(drawn.size);
            let visible = strip_escapes(&frame.live.join("\n"));
            assert!(visible.contains("Thinking… · Read"), "{visible}");
            assert!(!visible.contains("Check the owner"), "{visible}");
            drawn
                .app
                .tick_at(Instant::now() + Duration::from_millis(501));
            let frame = drawn.app.frame(drawn.size);
            let visible = strip_escapes(&frame.live.join("\n"));
            assert!(visible.contains("Thinking… · Check"), "{visible}");
            thought.streaming = false;
            thought.elapsed_ms = Some(18000);
            thought.text.push_str(". Keep the owner.");
            thought.display = Some("Keep the owner.".into());
            show(&mut drawn, vec![std::sync::Arc::new(thought)]);
            let history = strip_escapes(&drawn.app.reflow_history(cols as usize).join("\n"));
            assert!(history.contains("Thought for 18.0s · Keep"), "{history}");
            assert!(!history.contains("unfinished"), "{history}");
            assert_eq!(history.matches("Thought for 18.0s").count(), 1, "{history}");
        }
    }
}

#[test]
pub(super) fn fullscreen_live_thinking_collapses_by_mouse_and_keeps_choices_when_settled() {
    use crate::ui::render::fullscreen::FullScreen;
    use crate::ui::render::panel::strip_escapes;
    use crate::ui::terminal::{MouseEvent, MouseKind};

    for cols in [100, 32] {
        let mut drawn = attached();
        drawn.size = (cols, 40);
        drawn.app.set_fullscreen(true);
        drawn.app.thinking_detail = Detail::Expanded;
        let mut thought = (*message(false)).clone();
        thought.row_id = "live-thought".into();
        thought.kind = RowKind::Thinking;
        thought.streaming = true;
        thought.text = "Read callers.\nKeep locks.".into();
        thought.display = Some("Keep locks.".into());
        show(&mut drawn, vec![std::sync::Arc::new(thought.clone())]);
        let mut screen = FullScreen::new(drawn.size, false);
        let mut emu = crate::ui::render::testterm::Emu::new(cols as usize, 40);
        let frame = drawn.app.frame(drawn.size);
        emu.feed(&screen.render(&frame, drawn.size, &drawn.app.palette, &drawn.app));
        assert!(
            emu.rows_text()
                .iter()
                .any(|row| row.trim_start().starts_with('│') && row.contains("Read callers.")),
            "fullscreen={cols}: the streaming expanded thought draws its rail: {:?}",
            emu.rows_text()
        );
        let body_row = emu
            .rows_text()
            .iter()
            .position(|row| row.contains("Read callers."))
            .expect("live thought body is visible") as u16;
        for kind in [MouseKind::Press, MouseKind::Release] {
            screen.mouse(
                MouseEvent {
                    kind,
                    column: 6,
                    row: body_row,
                },
                &drawn.app,
            );
        }
        let Some(MouseOutcome::Click { block: None, row }) =
            screen.pending_click(&drawn.app, Instant::now() + Duration::from_millis(401))
        else {
            panic!("live body must defer its collapse gesture");
        };
        assert!(
            drawn.app.has_detail_rail(None, row),
            "fullscreen={cols}: a live streaming thought row belongs to the detail rail"
        );
        assert!(drawn.app.click(None, row, cols as usize));
        let frame = drawn.app.frame(drawn.size);
        let visible = strip_escapes(&frame.live.join("\n"));
        assert!(visible.contains("Thinking… · Keep locks."), "{visible}");
        assert!(!visible.contains("Read callers."), "{visible}");
        let header = frame
            .live
            .iter()
            .position(|row| row.contains("Thinking…"))
            .unwrap();
        assert!(drawn.app.click(None, header, cols as usize));
        let frame = drawn.app.frame(drawn.size);
        assert!(strip_escapes(&frame.live.join("\n")).contains("Read callers."));
        let body = frame
            .live
            .iter()
            .position(|row| row.contains("Read callers."))
            .unwrap();
        assert!(drawn.app.click(None, body, cols as usize));

        thought.provisional_id = Some(thought.row_id.clone());
        thought.row_id = "written-thought".into();
        show(&mut drawn, vec![std::sync::Arc::new(thought.clone())]);
        let frame = drawn.app.frame(drawn.size);
        assert!(!strip_escapes(&frame.live.join("\n")).contains("Read callers."));
        thought.streaming = false;
        thought.elapsed_ms = Some(1200);
        show(&mut drawn, vec![std::sync::Arc::new(thought)]);
        let history = strip_escapes(&drawn.app.reflow_history(cols as usize).join("\n"));
        assert!(history.contains("Keep"), "{history}");
        assert!(!history.contains("Read callers."), "{history}");
    }
}

#[test]
pub(super) fn fullscreen_thinking_bodies_collapse_without_moving_titles_or_other_block_actions() {
    use crate::ui::render::panel::strip_escapes;

    for cols in [100, 60, 40, 32] {
        let mut drawn = attached();
        drawn.size = (cols, 40);
        drawn.app.fullscreen = true;
        let mut thought = (*message(false)).clone();
        thought.row_id = "thought-main".into();
        thought.kind = RowKind::Thinking;
        thought.text = "先确认边界。\nInspect e\u{301} and 👩‍💻 before changing the owner.".into();
        thought.display = Some("先确认边界。".into());
        thought.elapsed_ms = Some(18000);
        show(&mut drawn, vec![std::sync::Arc::new(thought.clone())]);
        let at = drawn
            .app
            .history
            .iter()
            .position(|block| matches!(block, Block::Thinking { .. }))
            .unwrap();
        let id = drawn.app.dropped + at;
        let collapsed = strip_escapes(&drawn.app.rows(at, cols as usize).join("\n"));
        assert!(drawn.app.click(Some(id), 1, cols as usize));
        let expanded = strip_escapes(&drawn.app.rows(at, cols as usize).join("\n"));
        assert_eq!(
            collapsed
                .lines()
                .find(|row| row.contains("Thought"))
                .unwrap()
                .find("Thought"),
            expanded
                .lines()
                .find(|row| row.contains("Thought"))
                .unwrap()
                .find("Thought")
        );
        assert!(expanded.contains("先确认边界。"), "{expanded}");
        assert!(
            drawn
                .app
                .thinking_body(Some(id), cols as usize, 2)
                .is_some()
        );
        assert!(drawn.app.click(Some(id), 3, cols as usize));
        assert!(!drawn.app.click(Some(id), 3, cols as usize));
        drawn.app.rebuild_window(0);
        drawn.app.frame(drawn.size);
        assert!(drawn.app.history.iter().any(|block| matches!(
            block,
            Block::Thinking {
                expanded: false,
                ..
            }
        )));
        drawn.app.record(Block::Hook {
            row: crate::ui::transcript::block::HookRow::Context,
            body: "hook body".into(),
            expanded: true,
        });
        let hook = drawn.app.dropped + drawn.app.history.len() - 1;
        assert!(!drawn.app.click(Some(hook), 3, cols as usize));

        thought.row_id = "thought-side".into();
        drawn.app.snapshot.as_mut().unwrap().side = Some(SideLine {
            id: "side".into(),
            title: None,
            purpose: "inspect".into(),
            state: LineState::Working,
            rows: vec![std::sync::Arc::new(thought)],
        });
        let frame = drawn.app.frame(drawn.size);
        let (_, _, key, _) = frame
            .thought_rows
            .iter()
            .find(|(_, _, _, body)| !*body)
            .expect("side header hit");
        assert!(drawn.app.click_panel_thought(key, false));
        let frame = drawn.app.frame(drawn.size);
        let (_, columns, key, _) = frame
            .thought_rows
            .iter()
            .find(|(_, _, _, body)| *body)
            .expect("side body hit");
        assert!(
            columns.start > MARGIN && columns.end < cols as usize - MARGIN,
            "panel borders are not hits"
        );
        assert!(drawn.app.click_panel_thought(key, true));
        assert!(
            !drawn.app.click_panel_thought(key, true),
            "an old gesture never reopens the thought"
        );
        let frame = drawn.app.frame(drawn.size);
        assert!(frame.thought_rows.iter().all(|(_, _, _, body)| !*body));

        let mut task = background_task("member-task", "Review ownership");
        task.kind = crate::model::view::TaskKind::Member(
            crate::model::view::MemberTarget::Session("member".into()),
        );
        let mut panel = TasksPanel::new(drawn.app.snapshot.as_ref().unwrap(), None);
        panel.open_card(task);
        let mut member_thought = (*message(false)).clone();
        member_thought.row_id = "member-thought".into();
        member_thought.kind = RowKind::Thinking;
        member_thought.text = "A member checks cancellation. More unfinished text".into();
        member_thought.display = Some("A member checks cancellation.".into());
        panel.member(
            "member",
            Box::new(ViewSnapshot {
                session_id: "member".into(),
                focus: "main".into(),
                rows: vec![std::sync::Arc::new(member_thought)],
                ..ViewSnapshot::default()
            }),
            crate::model::view::MemberConversationState::Live,
            None,
            None,
        );
        drawn.app.prompt = Some(Prompt::Tasks(panel));
        drawn.app.frame(drawn.size);
        assert!(
            drawn
                .app
                .rows(1, cols as usize)
                .join("\n")
                .contains("A member")
        );
        assert!(drawn.app.click(Some(1), 1, cols as usize));
        drawn.app.frame(drawn.size);
        assert!(
            drawn
                .app
                .rows(1, cols as usize)
                .join("\n")
                .contains("unfinished text")
        );
        assert!(drawn.app.click(Some(1), 3, cols as usize));
        drawn.app.frame(drawn.size);
        assert!(
            !drawn
                .app
                .rows(1, cols as usize)
                .join("\n")
                .contains("unfinished text")
        );
        assert!(!drawn.app.click(Some(1), 3, cols as usize));
    }
}

#[test]
pub(super) fn fullscreen_tools_keep_each_level_independent_across_live_settle_and_rebuild() {
    use crate::ui::render::panel::strip_escapes;

    let call = |request: &str, id: &str, parent: Option<&str>, name: &str, output: &str| {
        let mut row = (*message(false)).clone();
        row.row_id = serde_json::to_string(&(request, id)).unwrap();
        row.kind = RowKind::ToolCall;
        row.text.clear();
        row.call_id = Some(id.into());
        row.batch = Some(request.into());
        row.parent_call_id = parent.map(str::to_owned);
        row.tool_name = Some(name.into());
        row.tool_input = Some(serde_json::json!({"command": format!("echo {id}")}));
        row.result_text = Some(output.into());
        std::sync::Arc::new(row)
    };
    let text = |app: &mut App, cols: usize| {
        let frame = app.frame((cols as u16, 40));
        let rows = (0..app.len()).flat_map(|index| app.rows(index, cols));
        strip_escapes(&rows.chain(frame.live).collect::<Vec<_>>().join("\n"))
    };
    let toggle = |app: &mut App, label: &str, cols: usize| {
        let frame = app.frame((cols as u16, 40));
        let target = (0..app.len())
            .find_map(|index| {
                app.rows(index, cols)
                    .iter()
                    .enumerate()
                    .find_map(|(row, line)| {
                        let block = Some(app.dropped() + index);
                        (strip_escapes(line).contains(label)
                            && app.disclosure(block, Layout::new(cols), row).is_some())
                        .then_some((block, row))
                    })
            })
            .or_else(|| {
                frame.live.iter().enumerate().find_map(|(row, line)| {
                    (strip_escapes(line).contains(label)
                        && app.disclosure(None, Layout::new(cols), row).is_some())
                    .then_some((None, row))
                })
            })
            .unwrap_or_else(|| panic!("no header {label}: {}", text(app, cols)));
        assert!(app.click(target.0, target.1, cols));
    };
    let mut drawn = attached();
    drawn.app.set_fullscreen(true);
    let mut rows = vec![
        call("r1", "a", None, "exec", "alpha output"),
        call("r1", "b", None, "exec", "beta output"),
    ];
    std::sync::Arc::make_mut(&mut rows[0]).pending = true;
    std::sync::Arc::make_mut(&mut rows[0]).result_text = None;
    show(&mut drawn, rows.clone());
    let mut running = drawn.app.snapshot.as_ref().unwrap().clone();
    running.running = true;
    drawn.app.apply(Update::Snapshot(Box::new(running)));
    let before = text(&mut drawn.app, 80);
    assert!(drawn.app.tick_at(drawn.app.run_started.unwrap() + PULSE));
    let pulsing = text(&mut drawn.app, 80);
    assert_ne!(before, pulsing);
    assert!(pulsing.contains("• Running 2 commands"), "{pulsing}");
    toggle(&mut drawn.app, "Running 2 commands", 80);
    assert!(!text(&mut drawn.app, 80).contains("beta output"));
    toggle(&mut drawn.app, "echo a", 80);
    assert!(text(&mut drawn.app, 80).contains("Waiting for result"));
    assert!(!text(&mut drawn.app, 80).contains("beta output"));
    toggle(&mut drawn.app, "echo b", 80);
    toggle(&mut drawn.app, "echo b", 80);
    toggle(&mut drawn.app, "Running 2 commands", 80);
    toggle(&mut drawn.app, "Running 2 commands", 80);
    assert!(text(&mut drawn.app, 80).contains("Waiting for result"));
    assert!(text(&mut drawn.app, 80).contains("Running…"));
    std::sync::Arc::make_mut(&mut rows[0]).result_text = Some("partial output".into());
    show(&mut drawn, rows.clone());
    assert!(text(&mut drawn.app, 80).contains("partial output"));
    assert!(!text(&mut drawn.app, 80).contains("Waiting for result"));
    std::sync::Arc::make_mut(&mut rows[0]).pending = false;
    std::sync::Arc::make_mut(&mut rows[0]).result_text = Some("alpha output".into());
    show(&mut drawn, rows.clone());
    assert!(text(&mut drawn.app, 80).contains("alpha output"));
    assert!(!text(&mut drawn.app, 80).contains("beta output"));
    drawn.app.run_command("tools", "");
    drawn.app.run_command("tools", "");
    assert!(text(&mut drawn.app, 35).contains("alpha output"));
    assert!(!text(&mut drawn.app, 35).contains("beta output"));
    drawn.app.redraw_window();
    assert!(text(&mut drawn.app, 35).contains("alpha output"));
    assert!(!text(&mut drawn.app, 35).contains("beta output"));

    rows.extend([
        call("r2", "a", None, "exec", "another request"),
        call("r2", "b", None, "exec", "second request sibling"),
    ]);
    show(&mut drawn, rows.clone());
    assert!(text(&mut drawn.app, 80).contains("second request sibling"));
    let snapshot = drawn.app.snapshot.as_ref().unwrap().clone();
    for (session, branch) in [("s1", "line"), ("s2", "main")] {
        let mut other = snapshot.clone();
        other.session_id = session.into();
        other.focus = branch.into();
        if drawn.app.session_id != session {
            drawn
                .app
                .switch_session(session.into(), SwitchKind::Resumed);
        }
        drawn.app.apply(Update::Snapshot(Box::new(other)));
        assert!(text(&mut drawn.app, 80).contains("beta output"));
    }
    drawn.app.switch_session("s1".into(), SwitchKind::Resumed);
    drawn.app.apply(Update::Snapshot(Box::new(snapshot)));
    assert!(!text(&mut drawn.app, 80).contains("beta output"));

    drawn.app.tool_detail = Detail::Summary;
    let tree = vec![
        call("tree", "parent-a", None, "run_js", ""),
        call("tree", "parent-b", None, "run_js", ""),
        call("tree", "one", Some("parent-a"), "exec", "first child"),
        call("tree", "nested", Some("parent-a"), "run_js", ""),
        call("tree", "deep", Some("nested"), "exec", "deep output"),
        call("tree", "two", Some("parent-b"), "exec", "second child"),
    ];
    show(&mut drawn, tree);
    let visible = text(&mut drawn.app, 80);
    assert!(visible.contains("echo deep"), "{visible}");
    assert!(!visible.contains("deep output"), "{visible}");
    toggle(&mut drawn.app, "echo deep", 80);
    toggle(&mut drawn.app, "Ran code · 2 tool calls", 80);
    let visible = text(&mut drawn.app, 80);
    assert!(!visible.contains("echo one"), "{visible}");
    assert!(visible.contains("echo two"), "{visible}");
    toggle(&mut drawn.app, "Ran code · 2 tool calls", 80);
    assert!(text(&mut drawn.app, 80).contains("deep output"));
    assert!(!text(&mut drawn.app, 80).contains("second child"));

    let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    drawn.app.host = Box::new(Recorder(sent.clone()));
    let mut orphaned = vec![
        call("lazy", "a", None, "alpha-tool", "alpha result"),
        call("lazy", "b", None, "beta-tool", "beta result"),
    ];
    for row in &mut orphaned {
        std::sync::Arc::make_mut(row).tool_input = None;
    }
    show(&mut drawn, orphaned.clone());
    assert!(
        sent.borrow().is_empty(),
        "closed call details do not fetch origins"
    );
    toggle(&mut drawn.app, "Alpha-tool", 80);
    assert!(matches!(sent.borrow().as_slice(), [Command::ToolOrigin {
        request_id, call_id, ..
    }] if request_id == "lazy" && call_id == "a"));
    let resolved = std::sync::Arc::make_mut(&mut orphaned[0]);
    resolved.tool_input = Some(serde_json::json!({"text": "loaded alpha argument"}));
    resolved.tool_lookup_done = true;
    sent.borrow_mut().clear();
    show(&mut drawn, orphaned);
    let visible = text(&mut drawn.app, 80);
    assert!(visible.contains("loaded alpha argument"), "{visible}");
    assert!(
        !visible.contains("beta result"),
        "origin arrival preserves sibling disclosure"
    );
    assert!(
        sent.borrow().is_empty(),
        "origin arrival does not fetch closed siblings"
    );
}
