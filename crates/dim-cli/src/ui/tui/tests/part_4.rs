use super::*;

#[test]
fn fullscreen_tool_body_clicks_collapse_nearest_node_without_breaking_selection_links_or_cards() {
    use crate::model::view::{MemberCard, MemberTarget, TaskKind};
    use crate::ui::render::fullscreen::FullScreen;
    use crate::ui::terminal::{MouseEvent, MouseKind};

    let call = |request: &str,
                id: &str,
                parent: Option<&str>,
                name: &str,
                command: &str,
                output: Option<&str>| {
        let mut row = (*message(false)).clone();
        row.row_id = serde_json::to_string(&(request, id)).unwrap();
        row.kind = RowKind::ToolCall;
        row.text.clear();
        row.call_id = Some(id.into());
        row.batch = Some(request.into());
        row.parent_call_id = parent.map(str::to_owned);
        row.tool_name = Some(name.into());
        row.tool_input = Some(serde_json::json!({"command": command}));
        row.result_text = output.map(str::to_owned);
        std::sync::Arc::new(row)
    };
    let render =
        |app: &mut App, screen: &mut FullScreen, emu: &mut crate::ui::render::testterm::Emu| {
            let size = (96, 40);
            let frame = app.frame(size);
            emu.feed(&screen.render(&frame, size, &app.palette, app));
        };
    let find_row = |emu: &crate::ui::render::testterm::Emu, needle: &str| {
        emu.rows_text()
            .iter()
            .position(|row| row.contains(needle))
            .unwrap_or_else(|| panic!("missing row {needle}:\n{}", emu.rows_text().join("\n")))
            as u16
    };
    let click_at = |screen: &mut FullScreen, app: &App, column: u16, row: u16| {
        screen.mouse(
            MouseEvent {
                kind: MouseKind::Press,
                column,
                row,
            },
            app,
        );
        screen.mouse(
            MouseEvent {
                kind: MouseKind::Release,
                column,
                row,
            },
            app,
        )
    };

    let mut drawn = attached();
    drawn.size = (96, 40);
    drawn.app.set_fullscreen(true);
    drawn.app.tool_detail = Detail::Expanded;
    let mut screen = FullScreen::new(drawn.size, false);
    let mut emu = crate::ui::render::testterm::Emu::new(96, 40);

    let mut member_row = (*message(false)).clone();
    member_row.row_id = "member-call".into();
    member_row.kind = RowKind::ToolCall;
    member_row.text.clear();
    member_row.call_id = Some("member-call".into());
    member_row.batch = Some("r1".into());
    member_row.tool_name = Some("agent".into());
    member_row.tool_input = Some(serde_json::json!({"action": "request", "prompt": "check"}));
    let mut task = background_task("task-member", "Inspect diff");
    task.agent = Some("worker".into());
    task.kind = TaskKind::Member(MemberTarget::Session("member-1".into()));
    member_row.member = Some(Box::new(MemberCard {
        task,
        prompt: "Inspect diff".into(),
        model: Some("fixture".into()),
        activity: None,
        observation: None,
    }));

    show(
        &mut drawn,
        vec![
            call(
                "r1",
                "seq",
                None,
                "exec",
                "seq 1 8",
                Some("alpha https://example.com\n2\n3\n4\n5\n6\n7\n8"),
            ),
            call("r1", "sib", None, "exec", "echo sibling", Some("sib-body")),
            std::sync::Arc::new(member_row),
        ],
    );
    render(&mut drawn.app, &mut screen, &mut emu);

    let seq_header = find_row(&emu, "$ seq 1 8");
    let body_row = find_row(&emu, "alpha https://example.com");
    assert_eq!(
        screen.mouse(
            MouseEvent {
                kind: MouseKind::Move,
                column: 8,
                row: body_row,
            },
            &drawn.app,
        ),
        MouseOutcome::Ignored,
        "hover feedback stays on headers only"
    );
    assert_eq!(
        screen.mouse(
            MouseEvent {
                kind: MouseKind::Move,
                column: 8,
                row: seq_header,
            },
            &drawn.app,
        ),
        MouseOutcome::Redraw
    );

    let url_col = emu.row(body_row as usize).find("https://").unwrap() as u16 + 2;
    assert_eq!(
        click_at(&mut screen, &drawn.app, url_col, body_row),
        MouseOutcome::Open("https://example.com".into())
    );
    assert_eq!(screen.click_wait(Instant::now()), None);

    let alpha_col = emu.row(body_row as usize).find("alpha").unwrap() as u16;
    screen.mouse(
        MouseEvent {
            kind: MouseKind::Press,
            column: alpha_col,
            row: body_row,
        },
        &drawn.app,
    );
    screen.mouse(
        MouseEvent {
            kind: MouseKind::Drag,
            column: alpha_col + 4,
            row: body_row,
        },
        &drawn.app,
    );
    assert_eq!(
        screen.mouse(
            MouseEvent {
                kind: MouseKind::Release,
                column: alpha_col + 4,
                row: body_row,
            },
            &drawn.app,
        ),
        MouseOutcome::Copy("alpha".into())
    );
    assert_eq!(
        screen.pending_click(&drawn.app, Instant::now() + Duration::from_millis(500)),
        None
    );

    assert_eq!(
        click_at(&mut screen, &drawn.app, alpha_col, body_row),
        MouseOutcome::Ignored
    );
    assert_eq!(
        click_at(&mut screen, &drawn.app, alpha_col, body_row),
        MouseOutcome::Copy("alpha".into())
    );
    assert_eq!(
        screen.pending_click(&drawn.app, Instant::now() + Duration::from_millis(500)),
        None
    );

    let card_entry = find_row(&emu, "Open member conversation");
    let MouseOutcome::Click {
        block: Some(card_block),
        row: card_row,
    } = click_at(&mut screen, &drawn.app, 10, card_entry)
    else {
        panic!("member entry must click immediately without deferring");
    };
    assert_eq!(
        screen.card_at(&drawn.app, card_block, card_row).as_deref(),
        Some("task-member")
    );

    let five_row = find_row(&emu, "      5");
    assert_eq!(
        click_at(&mut screen, &drawn.app, 8, five_row),
        MouseOutcome::Ignored
    );
    let Some(MouseOutcome::Click { block, row }) =
        screen.pending_click(&drawn.app, Instant::now() + Duration::from_millis(401))
    else {
        panic!("tool body click must confirm after the multi-click window");
    };
    assert!(drawn.app.click(block, row, 96));
    render(&mut drawn.app, &mut screen, &mut emu);
    let visible = emu.rows_text().join("\n");
    assert!(visible.contains("▸ $ seq 1 8"), "{visible}");
    assert!(visible.contains("sib-body"), "sibling call stays open");
    assert!(
        visible.contains("Open member conversation"),
        "sibling member card stays open"
    );

    let card_task = find_row(&emu, "Task: Inspect diff");
    assert_eq!(
        click_at(&mut screen, &drawn.app, 10, card_task),
        MouseOutcome::Ignored
    );
    let Some(MouseOutcome::Click { block, row }) =
        screen.pending_click(&drawn.app, Instant::now() + Duration::from_millis(401))
    else {
        panic!("member card detail row must collapse its call");
    };
    assert!(drawn.app.click(block, row, 96));
    render(&mut drawn.app, &mut screen, &mut emu);
    let visible = emu.rows_text().join("\n");
    assert!(!visible.contains("Open member conversation"), "{visible}");
    assert!(visible.contains("sib-body"), "{visible}");

    let tree = vec![
        call("tree", "prog-a", None, "run_js", "", None),
        call("tree", "prog-b", None, "run_js", "", None),
        call("tree", "plain", Some("prog-a"), "exec", "true", Some("")),
        call(
            "tree",
            "child-b",
            Some("prog-b"),
            "exec",
            "echo b",
            Some("out-b"),
        ),
    ];
    show(&mut drawn, tree);
    render(&mut drawn.app, &mut screen, &mut emu);
    let plain_row = find_row(&emu, "$ true");
    assert_eq!(
        click_at(&mut screen, &drawn.app, 8, plain_row),
        MouseOutcome::Ignored
    );
    let Some(MouseOutcome::Click { block, row }) =
        screen.pending_click(&drawn.app, Instant::now() + Duration::from_millis(401))
    else {
        panic!("non-foldable child row must collapse its enclosing codemode");
    };
    assert!(drawn.app.click(block, row, 96));
    render(&mut drawn.app, &mut screen, &mut emu);
    let visible = emu.rows_text().join("\n");
    assert!(!visible.contains("$ true"), "{visible}");
    assert!(visible.contains("out-b"), "sibling codemode stays open");

    let mut single_plain = vec![call("batch-plain", "only", None, "exec", "true", Some(""))];
    show(&mut drawn, single_plain.clone());
    render(&mut drawn.app, &mut screen, &mut emu);
    let batch_child = find_row(&emu, "$ true");
    assert_eq!(
        click_at(&mut screen, &drawn.app, 8, batch_child),
        MouseOutcome::Ignored
    );
    let Some(MouseOutcome::Click { block, row }) =
        screen.pending_click(&drawn.app, Instant::now() + Duration::from_millis(401))
    else {
        panic!("non-foldable root row must collapse its batch");
    };
    assert!(drawn.app.click(block, row, 96));
    render(&mut drawn.app, &mut screen, &mut emu);
    let visible = emu.rows_text().join("\n");
    assert!(visible.contains("▸ ✓ Ran 1 command"), "{visible}");
    assert!(!visible.contains("$ true"), "{visible}");

    std::sync::Arc::make_mut(&mut single_plain[0]).batch = Some("live-run".into());
    std::sync::Arc::make_mut(&mut single_plain[0]).row_id = "live-call".into();
    std::sync::Arc::make_mut(&mut single_plain[0]).pending = true;
    std::sync::Arc::make_mut(&mut single_plain[0]).result_text = Some("live line".into());
    show(&mut drawn, single_plain.clone());
    render(&mut drawn.app, &mut screen, &mut emu);
    let live_body = find_row(&emu, "live line");
    assert_eq!(
        click_at(&mut screen, &drawn.app, 8, live_body),
        MouseOutcome::Ignored
    );
    drawn.app.toggle_tool_details();
    assert_eq!(
        screen.pending_click(&drawn.app, Instant::now() + Duration::from_millis(401)),
        None,
        "detail change invalidates a pending tool body collapse"
    );
    if drawn.app.take_reflow_request() {
        screen.relayout(drawn.size.0);
    }

    drawn.app.tool_detail = Detail::Expanded;
    show(&mut drawn, single_plain);
    render(&mut drawn.app, &mut screen, &mut emu);
    let live_body = find_row(&emu, "live line");
    assert_eq!(
        click_at(&mut screen, &drawn.app, 8, live_body),
        MouseOutcome::Ignored
    );
    let Some(MouseOutcome::Click { block: None, row }) =
        screen.pending_click(&drawn.app, Instant::now() + Duration::from_millis(401))
    else {
        panic!("live tool body click must collapse the running call");
    };
    assert!(drawn.app.click(None, row, 96));
    render(&mut drawn.app, &mut screen, &mut emu);
    let visible = emu.rows_text().join("\n");
    assert!(!visible.contains("live line"), "{visible}");
    assert!(visible.contains("▸ · true · Running…"), "{visible}");

    let mut scrolled = attached();
    scrolled.size = (92, 14);
    scrolled.app.set_fullscreen(true);
    scrolled.app.tool_detail = Detail::Expanded;
    scrolled.app.thinking_detail = Detail::Expanded;
    let mut screen = FullScreen::new(scrolled.size, false);
    let mut emu = crate::ui::render::testterm::Emu::new(92, 14);
    let draw_small =
        |app: &mut App, screen: &mut FullScreen, emu: &mut crate::ui::render::testterm::Emu| {
            let size = (92, 14);
            let frame = app.frame(size);
            emu.feed(&screen.render(&frame, size, &app.palette, app));
        };
    let fifteen = (1..=15)
        .map(|n| n.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    let mut reply = (*message(false)).clone();
    reply.row_id = "reply-1".into();
    reply.text = "First reply paragraph line one.\nFirst reply paragraph line two.\nFirst reply paragraph line three.\n\nSecond reply paragraph line one.\nSecond reply paragraph line two.\nSecond reply paragraph line three.".into();
    show(
        &mut scrolled,
        vec![
            call("r-tall", "seq15", None, "exec", "seq 1 15", Some(&fifteen)),
            std::sync::Arc::new(reply.clone()),
        ],
    );
    draw_small(&mut scrolled.app, &mut screen, &mut emu);
    while !emu.row(0).trim_start().starts_with("4 ") && emu.row(0).trim() != "4" {
        screen.scroll(-1);
        draw_small(&mut scrolled.app, &mut screen, &mut emu);
    }
    assert!(
        !emu.rows_text().iter().any(|row| row.contains("$ seq 1 15")),
        "header is scrolled above the viewport:\n{}",
        emu.rows_text().join("\n")
    );
    let five_row = find_row(&emu, "      5");
    assert_eq!(
        click_at(&mut screen, &scrolled.app, 8, five_row),
        MouseOutcome::Ignored
    );
    assert!(screen.resize((90, 14)));
    assert_eq!(
        screen.pending_click(&scrolled.app, Instant::now() + Duration::from_millis(401)),
        None,
        "resize right before the deadline cancels a pending body collapse"
    );
    assert!(screen.resize((92, 14)));
    draw_small(&mut scrolled.app, &mut screen, &mut emu);
    let five_row = find_row(&emu, "      5");
    assert_eq!(
        click_at(&mut screen, &scrolled.app, 8, five_row),
        MouseOutcome::Ignored
    );
    let Some(MouseOutcome::Click { block, row }) =
        screen.pending_click(&scrolled.app, Instant::now() + Duration::from_millis(401))
    else {
        panic!("scrolled tool body click must confirm after the multi-click window");
    };
    assert!(scrolled.app.click(block, row, 92));
    draw_small(&mut scrolled.app, &mut screen, &mut emu);
    let visible = emu.rows_text().join("\n");
    assert!(
        emu.row(0).contains("▸ $ seq 1 15"),
        "collapsed header re-anchors at top of viewport:\n{visible}"
    );
    assert!(
        visible.contains("First reply paragraph line one."),
        "first paragraph of reply stays in view:\n{visible}"
    );

    let mut thought = (*message(false)).clone();
    thought.row_id = "tall-thought".into();
    thought.kind = RowKind::Thinking;
    thought.text = (1..=15)
        .map(|n| format!("Thought step {n:02}"))
        .collect::<Vec<_>>()
        .join("\n\n");
    thought.display = Some("Thought step 01".into());
    thought.elapsed_ms = Some(4000);
    let mut scrolled_thought = attached();
    scrolled_thought.size = (92, 14);
    scrolled_thought.app.set_fullscreen(true);
    scrolled_thought.app.thinking_detail = Detail::Expanded;
    let mut screen = FullScreen::new(scrolled_thought.size, false);
    let mut emu = crate::ui::render::testterm::Emu::new(92, 14);
    show(
        &mut scrolled_thought,
        vec![std::sync::Arc::new(thought), std::sync::Arc::new(reply)],
    );
    draw_small(&mut scrolled_thought.app, &mut screen, &mut emu);
    while !emu.row(0).contains("Thought step 04") {
        screen.scroll(-1);
        draw_small(&mut scrolled_thought.app, &mut screen, &mut emu);
    }
    let step5 = find_row(&emu, "Thought step 05");
    assert_eq!(
        click_at(&mut screen, &scrolled_thought.app, 8, step5),
        MouseOutcome::Ignored
    );
    let Some(MouseOutcome::Click { block, row }) = screen.pending_click(
        &scrolled_thought.app,
        Instant::now() + Duration::from_millis(401),
    ) else {
        panic!("scrolled thought body click must confirm");
    };
    assert!(scrolled_thought.app.click(block, row, 92));
    draw_small(&mut scrolled_thought.app, &mut screen, &mut emu);
    let visible = emu.rows_text().join("\n");
    assert!(
        emu.row(0).contains("Thought for 4.0s"),
        "collapsed thought header re-anchors at top of viewport:\n{visible}"
    );
    assert!(
        visible.contains("First reply paragraph line one."),
        "first paragraph of reply stays in view after thought collapse:\n{visible}"
    );
}

#[test]
pub(super) fn fullscreen_command_previews_preserve_background_handoff_status() {
    use crate::ui::render::panel::strip_escapes;

    for background in [false, true] {
        for command in ["server --listen", "server --listen\necho ready"] {
            let mut drawn = attached();
            drawn.app.set_fullscreen(true);
            drawn.app.tool_detail = Detail::Expanded;
            let mut row = (*message(false)).clone();
            row.kind = RowKind::ToolCall;
            row.row_id = "command".into();
            row.call_id = Some("exec-call".into());
            row.batch = Some("exec-request".into());
            row.tool_name = Some("exec".into());
            row.tool_input = Some(serde_json::json!({
                "command": command,
                "runInBackground": background,
            }));
            row.result_text = Some("Execution completed".into());
            show(&mut drawn, vec![row.into()]);
            let frame = drawn.app.frame((96, 40));
            let rows: Vec<_> = (0..drawn.app.len())
                .flat_map(|index| drawn.app.rows(index, 96))
                .chain(frame.live)
                .collect();
            let rendered = strip_escapes(&rows.join("\n"));
            let header = rendered
                .lines()
                .find(|line| line.contains("$ server"))
                .unwrap();
            assert_eq!(header.contains("(detached)"), background, "{rendered}");
            assert!(!header.contains("echo ready"), "{rendered}");
            assert!(rendered.contains("Ran 1 command"), "{rendered}");
            assert_eq!(
                rendered.contains("Execution completed"),
                !background,
                "{rendered}"
            );
            if command.contains('\n') {
                assert!(rendered.contains("echo ready"), "{rendered}");
            }
        }
    }
}

#[test]
pub(super) fn fullscreen_file_tools_show_recorded_comparisons_not_proposed_or_current_content() {
    use crate::ui::render::panel::strip_escapes;

    for (name, diff, expected) in [
        (
            "edit",
            Some(
                "@@ -41,2 +41,2 @@\n-old value\n+new value\n context\n@@ -50 +50 @@\n-before\n+after\n",
            ),
            "Edit",
        ),
        (
            "write",
            Some("--- /dev/null\n+++ new.rs\n@@ -0,0 +1,2 @@\n+first line\n+second line\n"),
            "Create",
        ),
        (
            "write",
            Some("--- existing.rs\n+++ existing.rs\n@@ -1 +1 @@\n-old value\n+new value\n"),
            "Write",
        ),
        (
            "write",
            Some("--- existing.rs\n+++ existing.rs\n@@ -0,0 +1 @@\n+first line\n"),
            "Write",
        ),
        (
            "write",
            Some("--- existing.rs\n+++ existing.rs\n"),
            "No content changes.",
        ),
        (
            "write",
            None,
            "Before/after comparison is unavailable for this record.",
        ),
    ] {
        for state in ["done", "running", "failed"] {
            let mut drawn = attached();
            drawn.app.set_fullscreen(true);
            drawn.app.tool_detail = Detail::Expanded;
            let mut row = (*message(false)).clone();
            row.kind = RowKind::ToolCall;
            row.row_id = "file-operation".into();
            row.call_id = Some("file-call".into());
            row.batch = Some("file-request".into());
            row.tool_name = Some(name.into());
            row.tool_input = Some(
                serde_json::json!({"path":"src/file.rs", "content":"do not fabricate this input", "oldText":"not recorded old", "newText":"not recorded new"}),
            );
            row.result_text = Some(
                if state == "failed" {
                    "revision conflict"
                } else {
                    "completed"
                }
                .into(),
            );
            row.result_is_error = state == "failed";
            row.pending = state == "running";
            row.diff = diff.map(str::to_owned);
            show(&mut drawn, vec![row.into()]);
            let frame = drawn.app.frame((96, 40));
            let rows: Vec<_> = (0..drawn.app.len())
                .flat_map(|index| drawn.app.rows(index, 96))
                .chain(frame.live)
                .collect();
            let rendered = strip_escapes(&rows.join("\n"));
            assert!(!rendered.contains("fabricate"), "{rendered}");
            assert!(!rendered.contains("not recorded"), "{rendered}");
            if state == "done" {
                assert!(rendered.contains(expected), "{rendered}");
                if name == "edit" {
                    assert!(rendered.contains("41     −  old value"), "{rendered}");
                    assert!(rendered.contains("    41 +  new value"), "{rendered}");
                    assert!(rendered.contains("7 unchanged lines"), "{rendered}");
                }
            } else {
                assert!(!rendered.contains("Changes"), "{rendered}");
                assert!(!rendered.contains("old value"), "{rendered}");
                assert!(
                    rendered.contains(if state == "failed" {
                        "revision conflict"
                    } else {
                        "Waiting for result"
                    }),
                    "{rendered}"
                );
            }
            for (index, lines) in rows.iter().enumerate() {
                if strip_escapes(lines).contains("old value") {
                    assert!(
                        drawn
                            .app
                            .disclosure(Some(drawn.app.dropped()), Layout::new(96), index)
                            .is_none()
                    );
                }
            }
        }
    }
}

#[test]
pub(super) fn fullscreen_codemode_headers_match_state_children_and_available_details() {
    use crate::ui::render::panel::strip_escapes;

    let call = |id: &str, parent: Option<&str>, name: &str, state: &str| {
        let mut row = (*message(false)).clone();
        row.kind = RowKind::ToolCall;
        row.row_id = id.into();
        row.call_id = Some(id.into());
        row.batch = Some("code-request".into());
        row.parent_call_id = parent.map(str::to_owned);
        row.tool_name = Some(name.into());
        row.tool_input = Some(serde_json::json!({"command":"echo child"}));
        row.pending = state == "running";
        row.result_is_error = state == "failed";
        row.result_text = (state != "running").then(|| "code result".into());
        std::sync::Arc::new(row)
    };
    let visible_rows = |app: &mut App| {
        let frame = app.frame((96, 40));
        let mut rows = Vec::new();
        for index in 0..app.len() {
            for (row, line) in app.rows(index, 96).into_iter().enumerate() {
                rows.push((Some(app.dropped() + index), row, line));
            }
        }
        rows.extend(
            frame
                .live
                .into_iter()
                .enumerate()
                .map(|(row, line)| (None, row, line)),
        );
        rows
    };
    for state in ["done", "running", "failed"] {
        let mut drawn = attached();
        drawn.app.set_fullscreen(true);
        show(&mut drawn, vec![call("program-a", None, "run_js", state)]);
        let rows = visible_rows(&mut drawn.app);
        let (block, row) = rows
            .iter()
            .find_map(|(block, row, line)| {
                let line = strip_escapes(line);
                (line.contains("Ran code") || line.contains("Running code"))
                    .then_some((*block, *row))
            })
            .unwrap();
        assert_eq!(
            drawn.app.disclosure(block, Layout::new(96), row).is_some(),
            state != "done"
        );
        assert_eq!(drawn.app.click(block, row, 96), state != "done");
        if state != "done" {
            let rendered = strip_escapes(
                &visible_rows(&mut drawn.app)
                    .into_iter()
                    .map(|(_, _, line)| line)
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
            assert!(
                rendered.contains(if state == "running" {
                    "Waiting for result"
                } else {
                    "code result"
                }),
                "{rendered}"
            );
        }
    }
    for state in ["done", "running"] {
        for children in [0, 1, 2] {
            let mut drawn = attached();
            drawn.app.set_fullscreen(true);
            drawn.app.tool_detail = Detail::Expanded;
            let mut rows = vec![
                call("program-a", None, "run_js", state),
                call("program-b", None, "run_js", "done"),
            ];
            for child in 0..children {
                rows.push(call(
                    &format!("child-{child}"),
                    Some("program-a"),
                    "exec",
                    "done",
                ));
            }
            show(&mut drawn, rows);
            let rows = visible_rows(&mut drawn.app);
            let header = rows.iter().find_map(|(block, row, line)| {
                drawn
                    .app
                    .disclosure(*block, Layout::new(96), *row)
                    .filter(|key| key.contains("call:program-a"))
                    .map(|_| strip_escapes(line))
            });
            if children == 0 && state == "done" {
                assert!(header.is_none());
            } else {
                let header = header.unwrap();
                assert!(
                    header.contains(if state == "running" {
                        "Running code"
                    } else {
                        "Ran code"
                    }),
                    "{header}"
                );
                if children > 0 {
                    assert!(
                        header.contains(if children == 1 {
                            "1 tool call"
                        } else {
                            "2 tool calls"
                        }),
                        "{header}"
                    );
                    assert!(!header.contains("1 tool calls"), "{header}");
                } else {
                    assert!(!header.contains("tool calls"), "{header}");
                }
            }
        }
    }
}

pub(super) fn thought_body_fixture_row(row: &str) -> Option<&str> {
    row.trim_start()
        .strip_prefix('│')
        .filter(|body| !body.trim_end().ends_with('│'))
}

#[test]
pub(super) fn expanded_thinking_streams_into_native_history_without_repeating_on_completion() {
    let paragraphs = (1..=45)
        .map(|n| format!("Step{n:02}: inspect the lock before waiting."))
        .collect::<Vec<_>>();
    for synchronized in [false, true] {
        for separator in ["\n\n", " "] {
            let closes = separator == "\n\n";
            let mut drawn = Drawn::new((72, 20), Some(0), synchronized);
            drawn.app.thinking_detail = Detail::Expanded;
            let mut thought = (*message(false)).clone();
            thought.kind = RowKind::Thinking;
            thought.streaming = true;
            for end in 1..=paragraphs.len() {
                thought.row_id = if end < 10 {
                    "progress"
                } else {
                    "thinking-event"
                }
                .into();
                thought.provisional_id = (end >= 10).then(|| "progress".into());
                thought.text = paragraphs[..end].join(separator);
                show(&mut drawn, vec![std::sync::Arc::new(thought.clone())]);
                if end == 20 {
                    drawn.size = (45, 20);
                    drawn.emu = crate::ui::render::testterm::Emu::new(45, 20);
                    let rows = drawn.app.reflow_history(45);
                    let frame = drawn.app.frame(drawn.size);
                    let wanted = drawn.screen.wanted_for(drawn.size, frame.live.len());
                    let mut bytes = drawn.screen.rewrite(drawn.size, &rows, wanted);
                    bytes.extend(drawn.screen.render(&frame, drawn.size));
                    drawn.emu.feed(&bytes);
                }
                let transcript = drawn.transcript();
                if closes {
                    for n in 1..=end {
                        assert_eq!(
                            transcript.matches(&format!("Step{n:02}:")).count(),
                            1,
                            "{transcript}"
                        );
                    }
                } else {
                    assert_eq!(
                        transcript.matches(&format!("Step{end:02}:")).count(),
                        1,
                        "{transcript}"
                    );
                    let visible = transcript
                        .lines()
                        .filter_map(thought_body_fixture_row)
                        .flat_map(str::chars)
                        .filter(|ch| !ch.is_whitespace())
                        .collect::<String>();
                    let whole = paragraphs[..end]
                        .join(separator)
                        .chars()
                        .filter(|ch| !ch.is_whitespace())
                        .collect::<String>();
                    assert!(
                        !visible.is_empty() && whole.ends_with(&visible),
                        "{visible}"
                    );
                }
            }
            if closes {
                assert!(
                    drawn
                        .emu
                        .scrollback
                        .iter()
                        .any(|row| row.contains("Step01:"))
                );
            } else {
                assert!(
                    drawn.emu.scrollback.iter().all(|row| {
                        !row.contains('◆') && thought_body_fixture_row(row).is_none()
                    }),
                    "{:?}",
                    drawn.emu.scrollback
                );
            }
            let before = drawn.transcript();
            drawn.draw();
            assert_eq!(drawn.transcript(), before);
            let anchor = drawn.anchor();
            thought.streaming = false;
            thought.elapsed_ms = Some(2700);
            show(&mut drawn, vec![std::sync::Arc::new(thought)]);
            let transcript = drawn.transcript();
            for n in 1..=45 {
                assert_eq!(
                    transcript.matches(&format!("Step{n:02}:")).count(),
                    1,
                    "{transcript}"
                );
            }
            assert!(
                drawn
                    .emu
                    .scrollback
                    .iter()
                    .any(|row| row.contains("Step01:"))
            );
            assert!(transcript.contains("Thought for 2.7s"), "{transcript}");
            assert_eq!(transcript.matches("◆ Thought").count(), 2, "{transcript}");
            assert!(drawn.transcript().contains("Step45:"));
            if closes {
                assert_eq!(drawn.anchor(), anchor);
            } else {
                assert_eq!(drawn.anchor(), usize::from(drawn.size.1) - 4);
            }
        }
    }
}

#[test]
pub(super) fn fullscreen_file_totals_require_all_completed_comparisons() {
    use crate::ui::render::panel::strip_escapes;

    for complete in [false, true] {
        let mut drawn = attached();
        drawn.app.set_fullscreen(true);
        drawn.app.tool_detail = Detail::Expanded;
        let rows = ["first.rs", "second.rs"]
            .into_iter()
            .enumerate()
            .map(|(index, path)| {
                let mut row = (*message(false)).clone();
                row.kind = RowKind::ToolCall;
                row.row_id = path.into();
                row.call_id = Some(path.into());
                row.batch = Some("write-request".into());
                row.tool_name = Some("write".into());
                row.tool_input = Some(serde_json::json!({"path":path}));
                row.result_text = Some("Wrote file".into());
                row.diff =
                    (complete || index == 0).then(|| "@@ -1,1 +1,2 @@\n-old\n+new\n+extra".into());
                std::sync::Arc::new(row)
            })
            .collect();
        show(&mut drawn, rows);
        let _ = drawn.app.frame((96, 40));
        let rows = drawn.app.reflow_history(96);
        let rendered = strip_escapes(&rows.join("\n"));
        let header = rendered
            .lines()
            .find(|line| line.contains("Changed 2 files"))
            .unwrap();
        assert_eq!(header.contains("(+4 -2)"), complete, "{rendered}");
        assert_eq!(header.contains('('), complete, "{rendered}");
        assert!(rendered.contains("Write first.rs +2 −1"), "{rendered}");
        assert_eq!(
            rendered.contains("comparison is unavailable"),
            !complete,
            "{rendered}"
        );
    }
}

#[test]
pub(super) fn thinking_preserves_history_when_its_identity_changes_while_collapsed() {
    use crate::projection::Projection;
    use serde_json::json;

    for finish_while_collapsed in [false, true] {
        let mut drawn = Drawn::new((72, 20), Some(0), false);
        drawn.app.thinking_detail = Detail::Expanded;
        let mut projection = Projection::default();
        let text = (1..=30)
            .map(|n| format!("Step{n:02}: inspect the lock before waiting."))
            .collect::<Vec<_>>()
            .join("\n\n");
        projection.progress(
            &serde_json::from_value(json!({
                "sessionId": "s1", "branchId": "main", "requestId": "r1",
                "text": "", "textOffset": 0, "thinking": text, "thinkingOffset": 0,
            }))
            .unwrap(),
        );
        show(&mut drawn, projection.snapshot().rows);
        assert!(
            drawn
                .emu
                .scrollback
                .iter()
                .any(|row| row.contains("Step01:"))
        );

        let toggle = |drawn: &mut Drawn| {
            drawn.app.open_settings(Setting::ThinkingDetails);
            press(&mut drawn.app, KeyCode::Char(' '));
            press(&mut drawn.app, KeyCode::Esc);
            assert!(drawn.app.take_reflow_request());
            let rows = drawn.app.reflow_history(drawn.size.0 as usize);
            let frame = drawn.app.frame(drawn.size);
            let wanted = drawn.screen.wanted_for(drawn.size, frame.live.len());
            drawn.emu = crate::ui::render::testterm::Emu::new(72, 20);
            let mut bytes = drawn.screen.rewrite(drawn.size, &rows, wanted);
            bytes.extend(drawn.screen.render(&frame, drawn.size));
            drawn.emu.feed(&bytes);
        };
        toggle(&mut drawn);
        projection.apply(
            "main",
            &serde_json::from_value(json!({
                "id": "thought-event", "sequence": 1, "create_at": 1000,
                "type": "step", "name": "thinking",
                "data": {"turn_id": "t1", "request_id": "r1",
                    "delta": format!("{text}\n\nStep31: saved after collapsing.")},
            }))
            .unwrap(),
        );
        show(&mut drawn, projection.snapshot().rows);
        let finish: crate::wire::Event = serde_json::from_value(json!({
            "sequence": 2, "create_at": 4500, "type": "step", "name": "text",
            "data": {"turn_id": "t1", "request_id": "r1", "delta": "Answer."},
        }))
        .unwrap();
        if finish_while_collapsed {
            projection.apply("main", &finish);
            show(&mut drawn, projection.snapshot().rows);
        }
        toggle(&mut drawn);
        let assert_body = |drawn: &Drawn| {
            let transcript = drawn.transcript();
            for n in 1..=31 {
                assert_eq!(
                    transcript.matches(&format!("Step{n:02}:")).count(),
                    1,
                    "finish_while_collapsed={finish_while_collapsed}: {transcript}"
                );
            }
        };
        assert_body(&drawn);
        if !finish_while_collapsed {
            projection.apply("main", &finish);
            show(&mut drawn, projection.snapshot().rows);
            assert_body(&drawn);
            assert!(drawn.transcript().contains("Thought for 3.5s"));
        }
    }
}

#[test]
pub(super) fn thinking_commits_settlement_when_collapsed_before_the_completion_frame() {
    use crate::projection::Projection;
    use serde_json::json;

    for draw_completion in [false, true] {
        let mut drawn = Drawn::new((72, 20), Some(0), false);
        drawn.app.thinking_detail = Detail::Expanded;
        let mut projection = Projection::default();
        let text = (1..=20)
            .map(|n| format!("Step{n:02}: inspect the lock before waiting."))
            .collect::<Vec<_>>()
            .join("\n\n");
        projection.apply(
            "main",
            &serde_json::from_value(json!({
                "id": "thought", "sequence": 1, "create_at": 1000,
                "type": "step", "name": "thinking",
                "data": {"turn_id": "t1", "request_id": "r1", "delta": text},
            }))
            .unwrap(),
        );
        show(&mut drawn, projection.snapshot().rows);
        projection.apply(
            "main",
            &serde_json::from_value(json!({
                "sequence": 2, "create_at": 2500, "type": "step", "name": "text",
                "data": {"turn_id": "t1", "request_id": "r1", "delta": "Answer."},
            }))
            .unwrap(),
        );
        let mut snapshot = projection.snapshot();
        snapshot.session_id = "s1".into();
        snapshot.focus = "main".into();
        snapshot.history_complete = true;
        drawn.app.apply(Update::Snapshot(Box::new(snapshot)));
        if draw_completion {
            drawn.draw();
        }
        drawn.app.open_settings(Setting::ThinkingDetails);
        press(&mut drawn.app, KeyCode::Char(' '));
        press(&mut drawn.app, KeyCode::Esc);
        assert!(drawn.app.take_reflow_request());
        let rows = drawn.app.reflow_history(72);
        let frame = drawn.app.frame(drawn.size);
        let wanted = drawn.screen.wanted_for(drawn.size, frame.live.len());
        drawn.emu = crate::ui::render::testterm::Emu::new(72, 20);
        let mut bytes = drawn.screen.rewrite(drawn.size, &rows, wanted);
        bytes.extend(drawn.screen.render(&frame, drawn.size));
        drawn.emu.feed(&bytes);
        for _ in 0..2 {
            let transcript = drawn.transcript();
            assert_eq!(
                transcript.matches("Thought for 1.5s").count(),
                1,
                "draw_completion={draw_completion}: {transcript}"
            );
            drawn.draw();
        }
    }
}

#[test]
pub(super) fn thinking_commits_opening_rows_after_an_earlier_answer_finishes_revealing() {
    use crate::projection::Projection;
    use serde_json::json;

    for finish_while_held in [false, true] {
        let mut drawn = Drawn::new((72, 20), Some(0), false);
        drawn.app.thinking_detail = Detail::Expanded;
        let mut projection = Projection::default();
        let answer = format!(
            "AnswerFirst: {} AnswerLast.",
            "waiting for output. ".repeat(80)
        );
        projection.apply(
            "main",
            &serde_json::from_value(json!({
                "sequence": 1, "create_at": 1, "type": "step", "name": "text",
                "data": {"turn_id": "t0", "request_id": "r0", "delta": answer},
            }))
            .unwrap(),
        );
        show(&mut drawn, projection.snapshot().rows);
        projection.apply(
            "main",
            &serde_json::from_value(json!({
                "sequence": 2, "create_at": 2, "type": "step", "name": "model-output-end",
                "data": {"turn_id": "t0", "request_id": "r0", "status": "completed",
                    "finish_reason": "end_turn"},
            }))
            .unwrap(),
        );
        let text = (1..=20)
            .map(|n| format!("Step{n:02}: inspect the lock before waiting."))
            .collect::<Vec<_>>()
            .join("\n\n");
        projection.apply(
            "main",
            &serde_json::from_value(json!({
                "id": "thought", "sequence": 3, "create_at": 1000,
                "type": "step", "name": "thinking",
                "data": {"turn_id": "t1", "request_id": "r1", "delta": text},
            }))
            .unwrap(),
        );
        show(&mut drawn, projection.snapshot().rows);
        drawn.draw();
        let finish: crate::wire::Event = serde_json::from_value(json!({
            "sequence": 4, "create_at": 2500, "type": "step", "name": "text",
            "data": {"turn_id": "t1", "request_id": "r1", "delta": "AnswerNext."},
        }))
        .unwrap();
        if finish_while_held {
            projection.apply("main", &finish);
            show(&mut drawn, projection.snapshot().rows);
        }
        assert!(!drawn.transcript().contains("Step01:"));
        let (pace, shown) = drawn.app.revealed.get_mut("assistant-r0").unwrap();
        *shown = pace.advance(Instant::now() + Duration::from_secs(1), answer.len(), true);
        drawn.draw();
        let assert_body = |drawn: &Drawn| {
            let transcript = drawn.transcript();
            for n in 1..=20 {
                assert_eq!(
                    transcript.matches(&format!("Step{n:02}:")).count(),
                    1,
                    "finish_while_held={finish_while_held}: {transcript}"
                );
            }
            assert!(transcript.find("AnswerLast.").unwrap() < transcript.find("Step01:").unwrap());
        };
        assert_body(&drawn);
        if !finish_while_held {
            projection.apply("main", &finish);
            show(&mut drawn, projection.snapshot().rows);
        }
        assert_body(&drawn);
        assert_eq!(drawn.transcript().matches("Thought for 1.5s").count(), 1);
    }
}

#[test]
pub(super) fn thinking_keeps_every_character_across_wrapping_and_detail_changes() {
    for text in [
        "Inspect **the locking boundary** before waiting. ".repeat(20),
        "先检查**锁的边界**，等待任务前释放资源。\n\n继续检查下一步！".repeat(20),
        format!("prefix {} suffix", "abcdefghij".repeat(80)),
    ] {
        let closes = text.contains("\n\n");
        let mut drawn = Drawn::new((34, 20), Some(0), false);
        drawn.app.thinking_detail = Detail::Expanded;
        let mut thought = (*message(false)).clone();
        thought.kind = RowKind::Thinking;
        thought.streaming = true;
        for end in text.char_indices().map(|(at, c)| at + c.len_utf8()) {
            thought.text = text[..end].into();
            show(&mut drawn, vec![std::sync::Arc::new(thought.clone())]);
        }
        let body = |transcript: String| {
            transcript
                .lines()
                .filter_map(thought_body_fixture_row)
                .flat_map(str::chars)
                .filter(|c| !c.is_whitespace() && *c != '\0')
                .collect::<String>()
        };
        let expected: String = text
            .replace("**", "")
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        if closes {
            let transcript = drawn.transcript();
            assert_eq!(body(transcript.clone()), expected, "{transcript}");
        } else {
            assert!(
                drawn.emu.scrollback.iter().all(|row| {
                    !row.contains('◆')
                        && row
                            .trim_start()
                            .strip_prefix('│')
                            .is_none_or(|body| body.trim_end().ends_with('│'))
                }),
                "{:?}",
                drawn.emu.scrollback
            );
            let shown = body(drawn.transcript());
            assert!(!shown.is_empty() && expected.ends_with(&shown), "{shown}");
        }
        for expanded in [false, true] {
            drawn.app.thinking_detail = if expanded {
                Detail::Expanded
            } else {
                Detail::Collapsed
            };
            let rows = drawn.app.reflow_history(drawn.size.0 as usize);
            let frame = drawn.app.frame(drawn.size);
            let wanted = drawn.screen.wanted_for(drawn.size, frame.live.len());
            drawn.emu = crate::ui::render::testterm::Emu::new(34, 20);
            let mut bytes = drawn.screen.rewrite(drawn.size, &rows, wanted);
            bytes.extend(drawn.screen.render(&frame, drawn.size));
            drawn.emu.feed(&bytes);
            if expanded {
                if closes {
                    assert_eq!(body(drawn.transcript()), expected);
                } else {
                    assert!(
                        drawn.emu.scrollback.iter().all(|row| {
                            !row.contains('◆') && thought_body_fixture_row(row).is_none()
                        }),
                        "{:?}",
                        drawn.emu.scrollback
                    );
                    let shown = body(drawn.transcript());
                    assert!(!shown.is_empty() && expected.ends_with(&shown), "{shown}");
                }
            } else {
                assert!(drawn.transcript().contains("Thinking…"));
                assert!(body(drawn.transcript()).is_empty());
            }
        }
        thought.streaming = false;
        thought.elapsed_ms = Some(1500);
        show(&mut drawn, vec![std::sync::Arc::new(thought)]);
        assert_eq!(body(drawn.transcript()), expected);
    }
}

#[test]
pub(super) fn thinking_that_never_streamed_a_commit_settles_with_its_whole_body() {
    let mut drawn = Drawn::new((60, 24), Some(0), true);
    drawn.app.thinking_detail = Detail::Expanded;
    let mut thought = (*message(false)).clone();
    thought.row_id = "thought".into();
    thought.kind = RowKind::Thinking;
    thought.streaming = true;
    thought.text = "One unclosed paragraph that never stops".into();
    show(&mut drawn, vec![std::sync::Arc::new(thought.clone())]);
    assert!(
        drawn
            .emu
            .scrollback
            .iter()
            .all(|row| thought_body_fixture_row(row).is_none()),
        "{:?}",
        drawn.emu.scrollback
    );
    thought.streaming = false;
    thought.elapsed_ms = Some(900);
    show(&mut drawn, vec![std::sync::Arc::new(thought)]);
    let transcript = drawn.transcript();
    assert_eq!(
        transcript.matches("One unclosed paragraph").count(),
        1,
        "{transcript}"
    );
    assert!(transcript.contains("Thought for 0.9s"), "{transcript}");
    assert_eq!(
        transcript.matches("\u{25c6} Thought").count(),
        2,
        "{transcript}"
    );
}

pub(super) fn thinking_row(text: &str, streaming: bool) -> std::sync::Arc<ViewRow> {
    let mut thought = (*message(false)).clone();
    thought.row_id = "thought".into();
    thought.kind = RowKind::Thinking;
    thought.streaming = streaming;
    thought.text = text.into();
    std::sync::Arc::new(thought)
}

#[test]
pub(super) fn streaming_thinking_is_deferred_in_ui_and_cancelled_on_early_interrupt() {
    let mut drawn = Drawn::new((80, 24), Some(0), true);
    drawn.app.thinking_reveal_delay = THINKING_REVEAL_DELAY;
    drawn.app.thinking_detail = Detail::Expanded;
    let streaming = thinking_row("fast transient thought", true);
    drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        focus: "main".into(),
        running: true,
        rows: vec![streaming.clone()],
        ..ViewSnapshot::default()
    })));
    drawn.draw();
    let initial = drawn.transcript();
    assert!(
        !initial.contains("fast transient thought") && !initial.contains("Thinking…"),
        "streaming thinking stays hidden during the UI reveal delay: {initial}"
    );

    let cancelled = thinking_row("", false);
    drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        focus: "main".into(),
        running: false,
        rows: vec![cancelled],
        ..ViewSnapshot::default()
    })));
    drawn.draw();
    let after_cancel = drawn.transcript();
    assert!(
        !after_cancel.contains("fast transient thought") && !after_cancel.contains("Thought"),
        "an interrupt before the UI reveal delay elapses cancels display cleanly: {after_cancel}"
    );

    let resumed = thinking_row("sustained thought", true);
    drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        focus: "main".into(),
        running: true,
        rows: vec![resumed],
        ..ViewSnapshot::default()
    })));
    drawn.draw();
    assert!(
        !drawn.transcript().contains("sustained thought"),
        "still deferred before the UI delay elapses"
    );
    let revealed_at = Instant::now() + THINKING_REVEAL_DELAY + Duration::from_millis(1);
    assert!(
        drawn.app.tick_at(revealed_at),
        "ticking past the UI reveal delay schedules a redraw"
    );
    drawn.draw();
    assert!(
        drawn.transcript().contains("sustained thought"),
        "streaming thinking reveals once the UI delay elapses: {}",
        drawn.transcript()
    );
}

#[test]
pub(super) fn committed_thinking_displays_immediately_without_waiting_for_reveal_delay() {
    let mut drawn = Drawn::new((80, 24), Some(0), true);
    drawn.app.thinking_reveal_delay = THINKING_REVEAL_DELAY;
    drawn.app.thinking_detail = Detail::Expanded;
    let committed = thinking_row("committed thought", false);
    drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        focus: "main".into(),
        running: false,
        rows: vec![committed],
        ..ViewSnapshot::default()
    })));
    drawn.draw();
    assert!(
        drawn.transcript().contains("committed thought"),
        "committed thinking renders immediately: {}",
        drawn.transcript()
    );
}

#[test]
pub(super) fn an_open_fence_streams_without_feeding_committed_lines_to_the_renderer() {
    let mut drawn = Drawn::new((60, 24), Some(0), true);
    drawn.app.thinking_detail = Detail::Expanded;
    let opener = "```rust\n";
    let body: Vec<String> = (0..12)
        .map(|n| format!("fn step{n}() {{ step{n}(); }}\n"))
        .collect();
    let mut text = opener.to_owned();
    show(&mut drawn, vec![thinking_row(&text, true)]);
    for line in &body {
        text.push_str(line);
        show(&mut drawn, vec![thinking_row(&text, true)]);
    }
    let rendered = drawn.app.markdown.rendered.borrow();
    let first_done = body[0].trim_end().to_owned();
    for source in rendered.iter() {
        assert!(
            !source.contains(&first_done),
            "a completed line re-entered the renderer: {source:?}"
        );
    }
    assert!(
        rendered
            .iter()
            .all(|source| !source.contains("step10") || !source.contains("step5")),
        "no render spans several completed lines: {rendered:?}"
    );
    drop(rendered);

    text.push_str("```\n");
    text.push_str("After the fence.\n");
    show(&mut drawn, vec![thinking_row(&text, true)]);
    show(&mut drawn, vec![thinking_row(&text, false)]);
    drawn.draw();
    let transcript = drawn.transcript();
    for n in 0..12 {
        let needle = format!("step{n}() {{");
        assert_eq!(
            transcript.matches(&needle).count(),
            1,
            "step{n} appears {} times: {transcript}",
            transcript.matches(&needle).count()
        );
    }
}

#[test]
pub(super) fn settling_inside_a_fence_commits_every_row_exactly_once() {
    let mut drawn = Drawn::new((60, 24), Some(0), true);
    drawn.app.thinking_detail = Detail::Expanded;
    let mut text = "```rust\nfn alpha() {}\nfn beta() {}\n".to_owned();
    show(&mut drawn, vec![thinking_row(&text, true)]);
    text.push_str("fn gamma() {}\nfn delta");
    show(&mut drawn, vec![thinking_row(&text, true)]);
    show(&mut drawn, vec![thinking_row(&text, false)]);
    drawn.draw();
    drawn.draw();
    let transcript = drawn.transcript();
    for needle in ["fn alpha()", "fn beta()", "fn gamma()", "fn delta"] {
        assert_eq!(
            transcript.matches(needle).count(),
            1,
            "{needle} appears {} times: {transcript}",
            transcript.matches(needle).count()
        );
    }
}

#[test]
pub(super) fn an_untagged_fence_settles_as_code_without_a_literal_closer() {
    let mut drawn = Drawn::new((60, 24), Some(0), true);
    drawn.app.thinking_detail = Detail::Expanded;
    let mut text = "```\nalpha = 1;\nbeta = 2;\n".to_owned();
    show(&mut drawn, vec![thinking_row(&text, true)]);
    text.push_str("gamma = 3");
    show(&mut drawn, vec![thinking_row(&text, true)]);
    show(&mut drawn, vec![thinking_row(&text, false)]);
    drawn.draw();
    drawn.draw();
    let transcript = drawn.transcript();
    for needle in ["alpha = 1;", "beta = 2;", "gamma = 3"] {
        assert_eq!(
            transcript.matches(needle).count(),
            1,
            "{needle} appears {} times: {transcript}",
            transcript.matches(needle).count()
        );
    }
    assert!(
        transcript.contains("    alpha = 1;"),
        "the untagged fence body keeps its code indentation: {transcript}"
    );
    let markers = transcript
        .lines()
        .filter(|line| line.trim_end().ends_with("```"))
        .count();
    assert_eq!(markers, 0, "no literal fence marker row: {transcript}");
}

#[test]
pub(super) fn a_closer_arriving_with_body_lines_commits_each_once() {
    let mut drawn = Drawn::new((60, 24), Some(0), true);
    drawn.app.thinking_detail = Detail::Expanded;
    let mut text = "```rust\nfn first() {}\n".to_owned();
    show(&mut drawn, vec![thinking_row(&text, true)]);
    text.push_str("fn second() {}\nfn third() {}\n```\n");
    show(&mut drawn, vec![thinking_row(&text, true)]);
    show(&mut drawn, vec![thinking_row(&text, false)]);
    drawn.draw();
    let transcript = drawn.transcript();
    for needle in ["fn first()", "fn second()", "fn third()"] {
        assert_eq!(
            transcript.matches(needle).count(),
            1,
            "{needle} appears {} times: {transcript}",
            transcript.matches(needle).count()
        );
    }
}

#[test]
pub(super) fn a_closer_and_the_following_block_in_one_frame_stay_in_order() {
    let mut drawn = Drawn::new((60, 24), Some(0), true);
    drawn.app.thinking_detail = Detail::Expanded;
    let mut text = "```rust\nfn only() {}\n".to_owned();
    show(&mut drawn, vec![thinking_row(&text, true)]);
    text.push_str("```\n\nAfter the fence.\n\nTrailing block");
    show(&mut drawn, vec![thinking_row(&text, true)]);
    text.push_str(" grows.");
    show(&mut drawn, vec![thinking_row(&text, true)]);
    show(&mut drawn, vec![thinking_row(&text, false)]);
    drawn.draw();
    let transcript = drawn.transcript();
    for needle in ["fn only()", "After the fence.", "Trailing block"] {
        assert_eq!(
            transcript.matches(needle).count(),
            1,
            "{needle} appears {} times: {transcript}",
            transcript.matches(needle).count()
        );
    }
    let fence_at = transcript.find("fn only()").unwrap();
    let after_at = transcript.find("After the fence.").unwrap();
    assert!(
        fence_at < after_at,
        "the fence body precedes the paragraph: {transcript}"
    );
    assert!(
        !transcript.contains("    After the fence."),
        "the paragraph must not render as fence body: {transcript}"
    );
}

#[test]
pub(super) fn a_resized_open_fence_settles_at_eof_without_losing_rows() {
    for sizes in [
        [(70u16, 24u16), (40u16, 24u16)],
        [(40u16, 24u16), (70u16, 24u16)],
    ] {
        let mut drawn = Drawn::new(sizes[0], Some(0), true);
        drawn.app.thinking_detail = Detail::Expanded;
        let mut text = "```\nfn alpha() {}\nfn beta() {}\n".to_owned();
        show(&mut drawn, vec![thinking_row(&text, true)]);
        text.push_str("fn gamma() {}\n");
        show(&mut drawn, vec![thinking_row(&text, true)]);
        for size in [sizes[1], sizes[0]] {
            drawn.size = size;
            drawn.emu = crate::ui::render::testterm::Emu::new(size.0 as usize, size.1 as usize);
            drawn.screen = Screen::new(size, true);
            drawn.app.reflow_requested = true;
            let _ = drawn.app.take_reflow_request();
            let rows = drawn.app.reflow_history(size.0 as usize);
            let frame = drawn.app.frame(drawn.size);
            let wanted = drawn.screen.wanted_for(drawn.size, frame.live.len());
            let mut bytes = drawn.screen.rewrite(drawn.size, &rows, wanted);
            bytes.extend(drawn.screen.render(&frame, drawn.size));
            drawn.emu.feed(&bytes);
            drawn.draw();
        }
        text.push_str("fn delta() {}");
        show(&mut drawn, vec![thinking_row(&text, true)]);
        show(&mut drawn, vec![thinking_row(&text, false)]);
        drawn.draw();
        let transcript = drawn.transcript();
        for needle in ["fn alpha()", "fn beta()", "fn gamma()", "fn delta()"] {
            assert_eq!(
                transcript.matches(needle).count(),
                1,
                "{sizes:?}: {needle} appears {} times: {transcript}",
                transcript.matches(needle).count()
            );
        }
        let markers = transcript
            .lines()
            .filter(|line| line.trim_end().ends_with("```"))
            .count();
        assert_eq!(
            markers, 0,
            "{sizes:?}: no literal fence marker row: {transcript}"
        );
    }
}

pub(super) struct StreamCase {
    pub(super) name: &'static str,
    pub(super) doc: &'static str,
    pub(super) width: u16,
    pub(super) chunking: Chunking,
    pub(super) resizes: &'static [(usize, u16)],
}

pub(super) enum Chunking {
    Chars,
    Fixed(usize),
    Lines,
}

pub(super) fn stream_frames(doc: &str, chunking: &Chunking) -> Vec<(String, bool)> {
    let mut ends: Vec<usize> = Vec::new();
    {
        let push = |ends: &mut Vec<usize>, end: usize| {
            let end = end.min(doc.len());
            if ends.last().is_none_or(|last| *last < end) {
                ends.push(end);
            }
        };
        match chunking {
            Chunking::Chars => {
                for (at, _) in doc.char_indices().skip(1) {
                    push(&mut ends, at);
                }
                push(&mut ends, doc.len());
            }
            Chunking::Fixed(n) => {
                let n = (*n).max(1);
                let mut end = 0;
                while end < doc.len() {
                    end += n;
                    while end < doc.len() && !doc.is_char_boundary(end) {
                        end += 1;
                    }
                    push(&mut ends, end);
                }
                push(&mut ends, doc.len());
            }
            Chunking::Lines => {
                for (at, _) in doc.match_indices('\n') {
                    push(&mut ends, at + 1);
                }
                push(&mut ends, doc.len());
            }
        }
    }
    ends.iter()
        .map(|&end| (doc[..end].to_owned(), true))
        .chain(std::iter::once((doc.to_owned(), false)))
        .collect()
}

pub(super) fn frame_hash(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

pub(super) const DIFF_GOLDEN_VERSION: &str = "0.0.0-golden";

pub(super) fn stream_case_hashes(case: &StreamCase) -> Vec<u64> {
    let mut drawn =
        Drawn::with_banner_version((case.width, 24), Some(0), true, Some(DIFF_GOLDEN_VERSION));
    let mut hashes = Vec::new();
    {
        let emit = |drawn: &mut Drawn, hashes: &mut Vec<u64>| {
            let frame = drawn.app.frame(drawn.size);
            let bytes = drawn.screen.render(&frame, drawn.size);
            hashes.push(frame_hash(&bytes));
            drawn.emu.feed(&bytes);
        };
        emit(&mut drawn, &mut hashes);
        let frames = stream_frames(case.doc, &case.chunking);
        for (index, (text, streaming)) in frames.iter().enumerate() {
            for &(after, width) in case.resizes {
                if index == after {
                    drawn.size = (width, 24);
                    drawn.emu = crate::ui::render::testterm::Emu::new(width as usize, 24);
                    drawn.screen = Screen::new((width, 24), true);
                    drawn.app.reflow_requested = true;
                    let _ = drawn.app.take_reflow_request();
                    let rows = drawn.app.reflow_history(width as usize);
                    let frame = drawn.app.frame(drawn.size);
                    let wanted = drawn.screen.wanted_for(drawn.size, frame.live.len());
                    let mut bytes = drawn.screen.rewrite(drawn.size, &rows, wanted);
                    bytes.extend(drawn.screen.render(&frame, drawn.size));
                    hashes.push(frame_hash(&bytes));
                    drawn.emu.feed(&bytes);
                }
            }
            let mut row = (*message(false)).clone();
            row.row_id = "answer".into();
            row.kind = RowKind::StreamingAssistant;
            row.streaming = *streaming;
            row.text = text.clone();
            drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
                session_id: "s1".into(),
                rows: vec![std::sync::Arc::new(row)],
                focus: "main".into(),
                history_complete: true,
                ..ViewSnapshot::default()
            })));
            let mut pace = crate::ui::transcript::reveal::Reveal::new(Instant::now());
            pace.advance(Instant::now(), text.len(), true);
            let end = pace.advance(Instant::now() + Duration::from_secs(2), text.len(), true);
            drawn.app.revealed.insert("answer".into(), (pace, end));
            emit(&mut drawn, &mut hashes);
        }
    }
    hashes
}

pub(super) const DIFF_CASES: &[StreamCase] = &[
    StreamCase {
        name: "prose",
        doc: "The quick brown fox jumps over the lazy dog.",
        width: 30,
        chunking: Chunking::Chars,
        resizes: &[],
    },
    StreamCase {
        name: "headings-lists",
        doc: "# Title\n\nIntro text.\n\n## Part one\n\n- alpha\n- beta\n- gamma\n\n## Part two\n\n1. first\n2. second\n",
        width: 40,
        chunking: Chunking::Lines,
        resizes: &[],
    },
    StreamCase {
        name: "fences",
        doc: "Before.\n\n```rust\nfn main() {\n    println!(\"hi\");\n}\n```\n\nAfter.\n",
        width: 40,
        chunking: Chunking::Fixed(4),
        resizes: &[],
    },
    StreamCase {
        name: "table",
        doc: "| a | b |\n|---|---|\n| 1 | 2 |\n| 3 | 4 |\n",
        width: 40,
        chunking: Chunking::Lines,
        resizes: &[],
    },
    StreamCase {
        name: "blockquote",
        doc: "> quoted words here\n> and more of them\n\nplain after\n",
        width: 36,
        chunking: Chunking::Fixed(5),
        resizes: &[],
    },
    StreamCase {
        name: "mermaid",
        doc: "Before.\n\n```mermaid\nflowchart LR\nA --> B\nB --> C\n```\n",
        width: 44,
        chunking: Chunking::Lines,
        resizes: &[],
    },
    StreamCase {
        name: "links",
        doc: "See [the docs](https://example.com/docs) and plain https://example.com links.\n",
        width: 40,
        chunking: Chunking::Fixed(6),
        resizes: &[],
    },
    StreamCase {
        name: "inline-marks",
        doc: "**bold** and *emphasis* with `inline code` and ~~strike~~ mixed in.\n",
        width: 36,
        chunking: Chunking::Fixed(4),
        resizes: &[],
    },
    StreamCase {
        name: "thematic-break",
        doc: "First part.\n\n---\n\nSecond part.\n",
        width: 36,
        chunking: Chunking::Lines,
        resizes: &[],
    },
    StreamCase {
        name: "resize-mid-prose",
        doc: "One two three four five six seven eight nine ten eleven twelve.\n",
        width: 40,
        chunking: Chunking::Fixed(5),
        resizes: &[(5, 24)],
    },
    StreamCase {
        name: "resize-mid-fence",
        doc: "```rust\nfn alpha() {}\nfn beta() {}\nfn gamma() {}\n```\n",
        width: 40,
        chunking: Chunking::Fixed(4),
        resizes: &[(7, 26)],
    },
    StreamCase {
        name: "resize-mid-table",
        doc: "| col | value |\n|-----|-------|\n| one | 1     |\n| two | 2     |\n",
        width: 40,
        chunking: Chunking::Lines,
        resizes: &[(2, 26)],
    },
    StreamCase {
        name: "resize-at-settle-list",
        doc: "- alpha\n- beta\n- gamma\n- delta\n",
        width: 36,
        chunking: Chunking::Fixed(5),
        resizes: &[(7, 24)],
    },
    StreamCase {
        name: "wide-chars",
        doc: "Thinking in \u{601d}\u{8003} fragments \u{788e}\u{7247}.\n",
        width: 40,
        chunking: Chunking::Fixed(2),
        resizes: &[],
    },
    StreamCase {
        name: "html-blocks",
        doc: "Before.\n\n<div>\nblock\n</div>\n\nAfter.\n",
        width: 40,
        chunking: Chunking::Lines,
        resizes: &[],
    },
    StreamCase {
        name: "untagged-chars-30",
        doc: "```\nplain text\nsecond line\n```\n",
        width: 30,
        chunking: Chunking::Chars,
        resizes: &[],
    },
    StreamCase {
        name: "unclosed-char-44",
        doc: "Intro\n\n```rust\nfn alpha() {\n    let value = 1;\n    println!(\"{value}\");\n}\n\nfn beta() {\n",
        width: 44,
        chunking: Chunking::Chars,
        resizes: &[],
    },
    StreamCase {
        name: "two-fences-40",
        doc: "```rust\nfn one() {}\n```\n\nmiddle text\n\n```rust\nfn two() {}\n```\n",
        width: 40,
        chunking: Chunking::Fixed(4),
        resizes: &[],
    },
    StreamCase {
        name: "list-indented",
        doc: "- item\n\n  ```\n  inside one\n  inside two\n",
        width: 36,
        chunking: Chunking::Fixed(4),
        resizes: &[],
    },
    StreamCase {
        name: "closer-with-tail-44",
        doc: "text before\n\n```rust\nfn beta() { let x = compute(x); }\n```\n\nAfter the fence.\n",
        width: 44,
        chunking: Chunking::Fixed(7),
        resizes: &[],
    },
    StreamCase {
        name: "blank-runs",
        doc: "First.\n\n\n\nSecond after blanks.\n",
        width: 36,
        chunking: Chunking::Lines,
        resizes: &[],
    },
];

pub(super) const DIFF_GOLDEN: &[(usize, &str)] = &[
    (
        0,
        "cbf29ce484222325,8805f46e87288dcd,fc702e47d0bc622c,e04d1f40a7bac269,cbf29ce484222325,c0cc0df19ddf02ea,307860e205207e13,220a534fcb05aed8,4adff8c2d92f002f,872a1c8edefad93e,cbf29ce484222325,19402d72b9ba81b4,f55d37a2b8ca4c1c,393b863563d4c3c7,fc2906cd89917232,57fda24db17336be,cbf29ce484222325,c8d2fca619d71fa8,83e43f4a0281e0b3,dbcaece40b7f3acf,cbf29ce484222325,9eb1a7681f2887e1,1b93f1a45da939f6,aee6a085a3dc0977,6d159b24d61e6403,87f2c86f775d5ed2,cbf29ce484222325,b563a8cb5fa8eab3,a452f58d294f05b1,968a22b17f6e4bd4,a061a2196a338626,cbf29ce484222325,420777bbf765e45a,d933c6d51c1f8ada,7b1ae54f90612e1d,cbf29ce484222325,c3410ae17a844861,e767fb69851f94e4,b8f2934fa777090e,a2e4cfcebe6fe9a5,cbf29ce484222325,1c8663a8695877f1,b01837859faeb13e,a44587d1a55706bb,e80b0f1f1994617f,cbf29ce484222325",
    ),
    (
        1,
        "cbf29ce484222325,3ef526f49ab93249,cbf29ce484222325,4fb6000c985cca6a,cbf29ce484222325,3bfd3d468ad1abdf,cbf29ce484222325,fa1f70261d92826e,0aa2ff1762940458,2bab122d5e1279d1,cbf29ce484222325,6b0598603b78089d,cbf29ce484222325,54c5f0e5a233552c,fdb07b7ca90a93f7,cbf29ce484222325",
    ),
    (
        2,
        "cbf29ce484222325,37ee046cdefe615c,e42bbd0b5a2cd8c8,228ff9c01cabb745,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,7b655010e076f476,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,c8ac8b78fd08efcb,cbf29ce484222325,dc6c3ca1c36aae41,6989a40bb9c26154,cbf29ce484222325",
    ),
    (
        3,
        "cbf29ce484222325,3b570aaa264d32df,42942aa05b31e8c7,23141b6468b5ae98,dd96e695e59d603f,cbf29ce484222325",
    ),
    (
        4,
        "cbf29ce484222325,2d02099eca1f7dec,9eefa51baa309d89,26655e4952912d45,67d2804b4d1313c9,483bbf0f5cd26032,94c4f683696e723e,8ce21535bbd257bd,fe691e3a25e14c1b,e29b736c5e3e980f,61a97381aad339ac,feee62545638154e,cbf29ce484222325",
    ),
    (
        5,
        "cbf29ce484222325,ef7d82be3b1f5b0b,cbf29ce484222325,655755d10c74e7c9,c6d2e7d26095e1fb,70f5b1a11cbe17ca,bd943c743835b171,45b33ac50229ab77,cbf29ce484222325",
    ),
    (
        6,
        "cbf29ce484222325,fd39b83d13d27830,297add020e2246d4,8e379c49eec46a0c,7be6ca09e1286c2a,4375d3011899a800,c147f397c82184b0,0e181318229817f4,58413f220de49909,b72fb669fb34e892,a65ebf90159b58bc,29e15465ef31a2c5,7d34211787bd171f,391efbbfb9f05fa8,cbf29ce484222325",
    ),
    (
        7,
        "cbf29ce484222325,09f2d425a806aa68,9b9a44b491d57fb2,5ef8d8809406062f,e44f5b07bff56e77,d4256b43bc78aceb,7dc0309668952528,6b1dfac8f7e65a68,6167fd813592d0ef,4e312f6a6fb80f05,76940f57041d7699,33b11ee406f6ed23,56c9f4c4509b7506,6a44e940af63f963,7e86228e95774704,1df4bf8b552b11e7,1dd268b9e3452652,96f721f46636c1e5,cbf29ce484222325",
    ),
    (
        8,
        "cbf29ce484222325,e30267f3fc27f028,cbf29ce484222325,8c1cdfd01a0c20d0,cbf29ce484222325,e510fa168adbe884,cbf29ce484222325",
    ),
    (
        9,
        "cbf29ce484222325,94770b24101ac512,65801950503609e9,527bb8c4901518bb,172aeb453676f037,6fdfa2727ba0df90,9f2764caa09e5e95,43338b0a93bf037f,188d9978eaa17ad1,ee290926de160f21,db31d15c4eea73b0,d7f09d1b6596a2fb,fd7095e785e78df5,386ed0e0ef140a27,57bdfb8960c9ccaf,cbf29ce484222325",
    ),
    (
        10,
        "cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,34c8e255e3e904f3,cbf29ce484222325,a18ed80f427ccc16,cbf29ce484222325,c1d4b222f580816a,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,60fecc1e69db9399,cbf29ce484222325,cbf29ce484222325",
    ),
    (
        11,
        "cbf29ce484222325,63472efb86c59f91,aaabd21bce06089f,25c3a9ee2f86e272,28c5dcc4db24754e,6a73d469e2822a2f,cbf29ce484222325",
    ),
    (
        12,
        "cbf29ce484222325,da60767e2433802f,a4a7b07978ed9def,626f869deecd5b87,f2422c3d08143c91,90d3649592f1daef,0d6dc56a2e517969,cbf29ce484222325,d2b9209832f51387,cbf29ce484222325",
    ),
    (
        13,
        "cbf29ce484222325,ac3bead5245bf992,3df430ae68a28830,9293f6d85116adcc,4cc8147a0752c4a7,2831762b76f054f4,2ff92e7d9fda1308,6f3c2f6a3ee36a41,78c007e8d27e8510,d2f187b641ef8bf2,a9e35660dc560cdf,3cffe2e8a760372b,104b1b5323211f54,057c132b0f51ade9,3e2211eea2828bb0,3d2ea5e1e9f7080f,5473b8dd09cb5f5d,cbf29ce484222325",
    ),
    (
        14,
        "cbf29ce484222325,8306ea9c71d40c0d,cbf29ce484222325,75fbdeba6670e918,751773dfec170d16,c633b58bc335d12f,cbf29ce484222325,019e3ecdd56d7539,cbf29ce484222325",
    ),
    (
        15,
        "cbf29ce484222325,74110ddf74178211,6f16662b8ef6f3a0,43cb548d9d71c182,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,86d9b3339012d2f5,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,228ff9c01cabb745,319a9ecb6cac109d,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325",
    ),
    (
        16,
        "cbf29ce484222325,f8478e4effeb30fb,ac7f516b82d5e6bc,3019fffd158ca756,1d3a51d0fda77e4e,642ba81863ba7d1d,cbf29ce484222325,cbf29ce484222325,1a1ce1e04815a1a1,457ae6ef2c1c7108,a25428a1668e1930,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,bc0ce4ff91e64422,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,228ff9c01cabb745,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,0ca207860b3a4d8d,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,228ff9c01cabb745,d1ac4ef089549ac2,228ff9c01cabb745,cbf29ce484222325,60679f117b78f04d,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,228ff9c01cabb745,cbf29ce484222325",
    ),
    (
        17,
        "cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,1d68ef1523f0fc17,25b458c7fbb78d4d,6d1139c23271d195,c2414e452f6611f8,89080b6da9bce529,8025d94b897e70a0,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,32ad70f9a2643c07,cbf29ce484222325,cbf29ce484222325",
    ),
    (
        18,
        "cbf29ce484222325,966786396292fd57,f44122c33d7b11a6,d77a95d2240cc120,56b0b60e5445afdd,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,9bf9c50e8ca5bbe6,cbf29ce484222325,228ff9c01cabb745,cbf29ce484222325",
    ),
    (
        19,
        "cbf29ce484222325,f5fe18bae098f904,68fe852fe6a5dc6f,a25428a1668e1930,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,809298f5b86c95a2,f033c04c2bf7a3ca,616b61f8bf266d95,b8a5e5e978d55a92,cbf29ce484222325",
    ),
    (
        20,
        "cbf29ce484222325,73f3a8d54f751cdf,cbf29ce484222325,cbf29ce484222325,cbf29ce484222325,4ac59c4c60de7250,cbf29ce484222325",
    ),
];

#[test]
pub(super) fn answer_streams_emit_exactly_the_bytes_the_reference_layout_pinned() {
    if std::env::var_os("DIFF_GOLDEN_PRINT").is_some() {
        for (index, case) in DIFF_CASES.iter().enumerate() {
            let hashes: Vec<String> = stream_case_hashes(case)
                .iter()
                .map(|hash| format!("{hash:016x}"))
                .collect();
            println!("        ({index}, \"{}\"),", hashes.join(","));
        }
        return;
    }
    assert_eq!(
        DIFF_GOLDEN.len(),
        DIFF_CASES.len(),
        "every case needs its golden"
    );
    for (index, case) in DIFF_CASES.iter().enumerate() {
        let golden = DIFF_GOLDEN
            .iter()
            .find(|(at, _)| *at == index)
            .unwrap_or_else(|| panic!("no golden for {}", case.name))
            .1;
        let want: Vec<u64> = golden
            .split(',')
            .map(|hex| u64::from_str_radix(hex, 16).expect("golden hex"))
            .collect();
        let got = stream_case_hashes(case);
        assert_eq!(
            got.len(),
            want.len(),
            "{}: emission count differs: got {} want {}",
            case.name,
            got.len(),
            want.len()
        );
        for (frame, (got, want)) in got.iter().zip(want.iter()).enumerate() {
            assert_eq!(
                got, want,
                "{}: emission {frame} differs: got {got:016x} want {want:016x}",
                case.name
            );
        }
    }
}

#[test]
pub(super) fn a_rewrapping_open_fence_neither_repeats_nor_reorders_rows() {
    let mut drawn = Drawn::new((40, 24), Some(0), true);
    drawn.app.thinking_detail = Detail::Expanded;
    let mut text = "```rust\n".to_owned();
    for n in 0..8 {
        text.push_str(&format!("let item_{n} = compute(item_{n});\n"));
    }
    show(&mut drawn, vec![thinking_row(&text, true)]);
    text.push_str("let item_8 = compute(");
    show(&mut drawn, vec![thinking_row(&text, true)]);
    text.push_str("item_8);\n");
    show(&mut drawn, vec![thinking_row(&text, true)]);
    for size in [(30u16, 24u16), (70, 24)] {
        drawn.size = size;
        drawn.emu = crate::ui::render::testterm::Emu::new(size.0 as usize, size.1 as usize);
        drawn.screen = Screen::new(size, true);
        drawn.app.reflow_requested = true;
        let _ = drawn.app.take_reflow_request();
        let rows = drawn.app.reflow_history(size.0 as usize);
        let frame = drawn.app.frame(drawn.size);
        let wanted = drawn.screen.wanted_for(drawn.size, frame.live.len());
        let mut bytes = drawn.screen.rewrite(drawn.size, &rows, wanted);
        bytes.extend(drawn.screen.render(&frame, drawn.size));
        drawn.emu.feed(&bytes);
        drawn.draw();
    }
    text.push_str("```\n");
    show(&mut drawn, vec![thinking_row(&text, true)]);
    show(&mut drawn, vec![thinking_row(&text, false)]);
    drawn.draw();
    let transcript = drawn.transcript();
    let mut last = 0;
    for n in 0..=8 {
        let needle = format!("let item_{n} =");
        let count = transcript.matches(&needle).count();
        assert_eq!(count, 1, "item_{n} appears {count} times: {transcript}");
        let at = transcript.find(&needle).unwrap();
        assert!(at >= last, "item_{n} out of order: {transcript}");
        last = at;
    }
}

#[test]
pub(super) fn an_opening_diagram_fence_never_hides_the_lines_before_it() {
    use crate::ui::render::panel::strip_escapes;

    let mut text = "Read callers.\nKeep locks.".to_owned();
    text.push_str("\n```mermaid\nflowchart LR\nA --> B");
    for fullscreen in [true, false] {
        let mut drawn = attached();
        drawn.size = (100, 40);
        drawn.app.set_fullscreen(fullscreen);
        drawn.app.thinking_detail = Detail::Expanded;
        let mut thought = (*message(false)).clone();
        thought.row_id = "diagram-thought".into();
        thought.kind = RowKind::Thinking;
        thought.streaming = true;
        thought.text = text.clone();
        thought.display = Some("diagram".into());
        show(&mut drawn, vec![std::sync::Arc::new(thought)]);
        drawn.draw();
        let transcript = drawn.transcript();
        let visible = strip_escapes(&transcript);
        assert_eq!(
            visible.matches("Read callers.").count(),
            1,
            "fullscreen={fullscreen}: the lines before the fence show once: {visible}"
        );
        assert_eq!(
            visible.matches("Keep locks.").count(),
            1,
            "fullscreen={fullscreen}: the last line before the fence shows once: {visible}"
        );
        assert!(
            visible.contains("drawing diagram"),
            "fullscreen={fullscreen}: the diagram segment is the placeholder: {visible}"
        );
        assert!(
            !visible.contains("flowchart LR"),
            "fullscreen={fullscreen}: the unfinished diagram itself stays hidden: {visible}"
        );
    }
}

#[test]
pub(super) fn thinking_marks_bold_code_and_fences_in_cell_styles_under_both_layouts() {
    use crate::ui::render::panel::strip_escapes;

    let text = "**bold move** and `inline_code`\n\n```rust\nlet x = 1;\n```\n";
    for fullscreen in [true, false] {
        let mut drawn = attached();
        drawn.size = (100, 40);
        drawn.app.set_fullscreen(fullscreen);
        drawn.app.thinking_detail = Detail::Expanded;
        let mut thought = (*message(false)).clone();
        thought.row_id = "styled-thought".into();
        thought.kind = RowKind::Thinking;
        thought.streaming = true;
        thought.text = text.into();
        thought.display = Some("styled".into());
        show(&mut drawn, vec![std::sync::Arc::new(thought)]);
        drawn.draw();
        let transcript = strip_escapes(&drawn.transcript());
        assert!(
            transcript.contains("bold move"),
            "fullscreen={fullscreen}: {transcript}"
        );
        assert!(
            transcript.contains("inline_code"),
            "fullscreen={fullscreen}: {transcript}"
        );
        assert!(
            transcript.contains("let x = 1;"),
            "fullscreen={fullscreen}: {transcript}"
        );
        assert!(
            transcript.lines().any(|row| {
                let row = row.trim_start();
                row.starts_with('│') && row.contains("    let x = 1;")
            }),
            "fullscreen={fullscreen}: the indented fence row has a thin rail: {transcript}"
        );
        let frame = drawn.app.frame(drawn.size);
        let mut raw: Vec<String> = frame.commits.clone();
        raw.extend(frame.live.iter().cloned());
        let joined = raw.join("\n");
        let bold_row = raw
            .iter()
            .find(|row| strip_escapes(row).contains("bold move"))
            .cloned()
            .or_else(|| {
                drawn
                    .app
                    .reflow_history(100)
                    .into_iter()
                    .find(|row| strip_escapes(row).contains("bold move"))
            })
            .expect("bold row");
        assert!(
            bold_row.contains("\x1b[1m"),
            "fullscreen={fullscreen}: bold SGR reaches the row: {bold_row:?}"
        );
        assert!(
            !joined.is_empty(),
            "fullscreen={fullscreen}: rows exist: {joined:?}"
        );
        let live = drawn.app.frame(drawn.size).live;
        if let Some(header) = live.iter().position(|row| row.contains("Thinking")) {
            assert!(
                drawn.app.click(None, header, 100),
                "fullscreen={fullscreen}"
            );
            let collapsed = drawn.app.frame(drawn.size);
            let now = strip_escapes(&collapsed.live.join("\n"));
            assert!(
                !now.contains("let x = 1;"),
                "fullscreen={fullscreen}: the styled thought collapsed: {now}"
            );
        }
    }
}

pub(super) fn resize_scenario(sizes: [(u16, u16); 2], timing: &str) {
    let mut drawn = Drawn::new(sizes[0], Some(0), true);
    drawn.app.thinking_detail = Detail::Expanded;
    let mut text = "```rust\n".to_owned();
    let mut shown = 0usize;
    let feed = |drawn: &mut Drawn, text: &str| {
        show(drawn, vec![thinking_row(text, true)]);
    };
    for n in 0..8u32 {
        text.push_str(&format!("let item_{n} = compute(item_{n});\n"));
        feed(&mut drawn, &text);
        shown = n as usize;
        let before_commit = timing == "before-commit" && n == 0;
        let mid_fence = timing == "mid-fence" && n == 4;
        if before_commit || mid_fence {
            for size in [sizes[1], sizes[0]] {
                drawn.size = size;
                drawn.emu = crate::ui::render::testterm::Emu::new(size.0 as usize, size.1 as usize);
                drawn.screen = Screen::new(size, true);
                drawn.app.reflow_requested = true;
                let _ = drawn.app.take_reflow_request();
                let rows = drawn.app.reflow_history(size.0 as usize);
                let frame = drawn.app.frame(drawn.size);
                let wanted = drawn.screen.wanted_for(drawn.size, frame.live.len());
                let mut bytes = drawn.screen.rewrite(drawn.size, &rows, wanted);
                bytes.extend(drawn.screen.render(&frame, drawn.size));
                drawn.emu.feed(&bytes);
                drawn.draw();
            }
        }
    }
    let _ = shown;
    text.push_str("```\n");
    feed(&mut drawn, &text);
    let mut settled_row = (*thinking_row(&text, false)).clone();
    settled_row.elapsed_ms = Some(2_300);
    show(&mut drawn, vec![std::sync::Arc::new(settled_row)]);
    drawn.draw();
    if timing == "at-settle" {
        for size in [sizes[1], sizes[0]] {
            drawn.size = size;
            drawn.emu = crate::ui::render::testterm::Emu::new(size.0 as usize, size.1 as usize);
            drawn.screen = Screen::new(size, true);
            drawn.app.reflow_requested = true;
            let _ = drawn.app.take_reflow_request();
            let rows = drawn.app.reflow_history(size.0 as usize);
            let frame = drawn.app.frame(drawn.size);
            let wanted = drawn.screen.wanted_for(drawn.size, frame.live.len());
            let mut bytes = drawn.screen.rewrite(drawn.size, &rows, wanted);
            bytes.extend(drawn.screen.render(&frame, drawn.size));
            drawn.emu.feed(&bytes);
            drawn.draw();
        }
    }
    drawn.draw();
    let transcript = drawn.transcript();
    let mut last = 0;
    for n in 0..8u32 {
        let needle = format!("let item_{n} =");
        let count = transcript.matches(&needle).count();
        assert_eq!(
            count, 1,
            "{timing} {sizes:?}: item_{n} appears {count} times: {transcript}"
        );
        let at = transcript.find(&needle).unwrap();
        assert!(
            at >= last,
            "{timing} {sizes:?}: item_{n} out of order: {transcript}"
        );
        last = at;
    }
    let elapsed_rows = transcript
        .lines()
        .filter(|row| row.contains("Thought for") || row.contains("Thinking for"))
        .count();
    assert_eq!(
        elapsed_rows, 1,
        "{timing} {sizes:?}: the elapsed-time chrome shows {elapsed_rows} times: {transcript}"
    );
}

pub(super) fn resize_once(drawn: &mut Drawn, size: (u16, u16)) {
    drawn.size = size;
    drawn.emu = crate::ui::render::testterm::Emu::new(size.0 as usize, size.1 as usize);
    drawn.screen = Screen::new(size, true);
    drawn.app.reflow_requested = true;
    let _ = drawn.app.take_reflow_request();
    let rows = drawn.app.reflow_history(size.0 as usize);
    let frame = drawn.app.frame(drawn.size);
    let wanted = drawn.screen.wanted_for(drawn.size, frame.live.len());
    let mut bytes = drawn.screen.rewrite(drawn.size, &rows, wanted);
    bytes.extend(drawn.screen.render(&frame, drawn.size));
    drawn.emu.feed(&bytes);
    drawn.draw();
}

#[test]
pub(super) fn a_thought_behind_a_streaming_answer_never_jumps_into_scrollback() {
    for sizes in [
        [(30u16, 24u16), (70u16, 24u16)],
        [(70u16, 24u16), (30u16, 24u16)],
    ] {
        let mut drawn = Drawn::new(sizes[0], Some(0), true);
        drawn.app.thinking_detail = Detail::Expanded;
        let mut answer = String::new();
        let mut thought = "before the fence.\n\n".to_owned();
        for n in 0..20 {
            thought.push_str(&format!("fn filler{n}() {{ filler{n}(); }}\n"));
        }
        thought.push_str("```rust\nlet hidden = compute(hidden);\nlet second = compute(second);\n");
        for n in 0..12u32 {
            answer.push_str(&format!(
                "the answer keeps growing steadily step {n} of the way "
            ));
            let mut answering = (*message(false)).clone();
            answering.row_id = "answer".into();
            answering.kind = RowKind::StreamingAssistant;
            answering.streaming = true;
            answering.text = answer.clone();
            show(
                &mut drawn,
                vec![std::sync::Arc::new(answering), thinking_row(&thought, true)],
            );
        }
        for size in [sizes[1], sizes[0]] {
            drawn.size = size;
            drawn.emu = crate::ui::render::testterm::Emu::new(size.0 as usize, size.1 as usize);
            drawn.screen = Screen::new(size, true);
            drawn.app.reflow_requested = true;
            let _ = drawn.app.take_reflow_request();
            let rows = drawn.app.reflow_history(size.0 as usize);
            let frame = drawn.app.frame(drawn.size);
            let wanted = drawn.screen.wanted_for(drawn.size, frame.live.len());
            let mut bytes = drawn.screen.rewrite(drawn.size, &rows, wanted);
            bytes.extend(drawn.screen.render(&frame, drawn.size));
            drawn.emu.feed(&bytes);
            drawn.draw();
        }
        drawn.draw();
        let scrollback: String = drawn.emu.scrollback.join("\n");
        assert!(
            !scrollback.contains("compute(hidden)"),
            "{sizes:?}: the thought jumped into scrollback ahead of the streaming answer: {scrollback}"
        );
        let transcript = drawn.transcript();
        for needle in ["filler3(); }", "compute(hidden)"] {
            let count = transcript.matches(needle).count();
            assert_eq!(
                count, 1,
                "{sizes:?}: {needle} appears {count} times after the resizes: {transcript}"
            );
        }
    }
}
#[test]
pub(super) fn resizing_neither_repeats_nor_reorders_fence_rows() {
    for sizes in [
        [(30u16, 24u16), (70u16, 24u16)],
        [(70u16, 24u16), (30u16, 24u16)],
    ] {
        for timing in ["before-commit", "mid-fence", "at-settle"] {
            resize_scenario(sizes, timing);
        }
    }
}

#[test]
pub(super) fn a_fence_settling_with_its_closer_and_prose_in_one_frame_publishes_them_once() {
    for resized in [false, true] {
        let mut drawn = Drawn::new((60, 24), Some(0), true);
        drawn.app.thinking_detail = Detail::Expanded;
        let mut text = "```rust\n".to_owned();
        for n in 0..8u32 {
            text.push_str(&format!("fn settle_{n}() {{ work({n}); }}\n"));
        }
        let end = text.len() / 2;
        show(&mut drawn, vec![thinking_row(&text[..end], true)]);
        show(&mut drawn, vec![thinking_row(&text, true)]);
        text.push_str("```\n\nSettled prose after the fence.\n");
        let mut settled = (*thinking_row(&text, false)).clone();
        settled.elapsed_ms = Some(2_600);
        drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
            session_id: "s1".into(),
            rows: vec![std::sync::Arc::new(settled)],
            focus: "main".into(),
            history_complete: true,
            ..ViewSnapshot::default()
        })));
        if resized {
            resize_once(&mut drawn, (40, 24));
            resize_once(&mut drawn, (60, 24));
        } else {
            drawn.draw();
        }
        drawn.draw();
        let transcript = drawn.transcript();
        for n in 0..8u32 {
            let needle = format!("fn settle_{n}()");
            assert_eq!(
                transcript.matches(&needle).count(),
                1,
                "resized={resized}: {needle} appears {} times: {transcript}",
                transcript.matches(&needle).count()
            );
        }
        assert_eq!(
            transcript.matches("Settled prose after the fence.").count(),
            1,
            "resized={resized}: the prose behind the closer appears {} times: {transcript}",
            transcript.matches("Settled prose after the fence.").count()
        );
        assert_eq!(
            transcript
                .lines()
                .filter(|row| row.contains("Thought for"))
                .count(),
            1,
            "resized={resized}: the elapsed footer shows {} times: {transcript}",
            transcript
                .lines()
                .filter(|row| row.contains("Thought for"))
                .count()
        );
        assert!(
            !transcript.contains("    Settled prose after the fence."),
            "resized={resized}: the prose must not render as fence body: {transcript}"
        );
    }
}

#[test]
pub(super) fn settlement_sharing_the_resize_frame_commits_its_footer_once() {
    for sizes in [
        [(70u16, 24u16), (40u16, 24u16)],
        [(40u16, 24u16), (70u16, 24u16)],
    ] {
        let mut drawn = Drawn::new(sizes[0], Some(0), true);
        drawn.app.thinking_detail = Detail::Expanded;
        let mut text = "before the fence.\n\n```rust\n".to_owned();
        for n in 0..10u32 {
            text.push_str(&format!("fn footer_{n}() {{ work({n}); }}\n"));
        }
        show(&mut drawn, vec![thinking_row(&text, true)]);
        text.push_str("```\n");
        show(&mut drawn, vec![thinking_row(&text, true)]);
        let mut settled = (*thinking_row(&text, false)).clone();
        settled.elapsed_ms = Some(3_100);
        drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
            session_id: "s1".into(),
            rows: vec![std::sync::Arc::new(settled)],
            focus: "main".into(),
            history_complete: true,
            ..ViewSnapshot::default()
        })));
        resize_once(&mut drawn, sizes[1]);
        drawn.draw();
        let transcript = drawn.transcript();
        assert_eq!(
            transcript
                .lines()
                .filter(|row| row.contains("Thought for") || row.contains("Thinking for"))
                .count(),
            1,
            "{sizes:?}: the elapsed footer shows {} times: {transcript}",
            transcript
                .lines()
                .filter(|row| row.contains("Thought for") || row.contains("Thinking for"))
                .count()
        );
        for needle in ["before the fence.", "fn footer_3()"] {
            assert_eq!(
                transcript.matches(needle).count(),
                1,
                "{sizes:?}: {needle} appears {} times: {transcript}",
                transcript.matches(needle).count()
            );
        }
    }
}

#[test]
pub(super) fn a_resized_frame_keeps_the_settled_thought_behind_the_revealing_answer() {
    for sizes in [
        [(70u16, 24u16), (40u16, 24u16)],
        [(40u16, 24u16), (70u16, 24u16)],
    ] {
        for thought_settles_in_resize in [true, false] {
            let mut drawn = Drawn::new(sizes[0], Some(0), true);
            drawn.app.thinking_detail = Detail::Expanded;
            let mut thought = "```rust\n".to_owned();
            for n in 0..30u32 {
                thought.push_str(&format!("fn behind_{n}() {{ work({n}); }}\n"));
            }
            thought.push_str("```\n");
            if !thought_settles_in_resize {
                thought.push_str("\nafter");
            }
            let mut answer = String::new();
            for n in 0..12u32 {
                answer.push_str(&format!("the answer reveals steadily step {n} of the way "));
                let mut answering = (*message(false)).clone();
                answering.row_id = "answer".into();
                answering.kind = RowKind::StreamingAssistant;
                answering.streaming = true;
                answering.text = answer.clone();
                let rows = if thought_settles_in_resize {
                    vec![std::sync::Arc::new(answering), thinking_row(&thought, true)]
                } else {
                    vec![std::sync::Arc::new(answering)]
                };
                show(&mut drawn, rows);
            }
            let mut answering = (*message(false)).clone();
            answering.row_id = "answer".into();
            answering.kind = RowKind::AssistantMessage;
            answering.streaming = false;
            answering.text = answer.clone();
            let rows = if thought_settles_in_resize {
                vec![
                    std::sync::Arc::new(answering.clone()),
                    thinking_row(&thought, true),
                ]
            } else {
                vec![std::sync::Arc::new(answering.clone())]
            };
            show(&mut drawn, rows);
            assert!(
                drawn.app.shown("answer") < answer.len(),
                "{sizes:?}: the answer must still be revealing"
            );
            let mut settled = (*thinking_row(&thought, !thought_settles_in_resize)).clone();
            if thought_settles_in_resize {
                settled.elapsed_ms = Some(1_900);
            }
            drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
                session_id: "s1".into(),
                rows: vec![std::sync::Arc::new(answering), std::sync::Arc::new(settled)],
                focus: "main".into(),
                history_complete: true,
                ..ViewSnapshot::default()
            })));
            resize_once(&mut drawn, sizes[1]);
            let scrollback: String = drawn.emu.scrollback.join("\n");
            assert!(
                !scrollback.contains("fn behind_0()") && !scrollback.contains("Thought for"),
                "{sizes:?} settle={thought_settles_in_resize}: the resize published the held thought ahead of the revealing answer: {scrollback}"
            );
            let revealed = scrollback.matches("of the way").count();
            assert!(
                revealed < 12,
                "{sizes:?} settle={thought_settles_in_resize}: the answer must not have finished revealing at the resize"
            );
            let (pace, shown) = drawn.app.revealed.get_mut("answer").unwrap();
            *shown = pace.advance(Instant::now() + Duration::from_secs(1), answer.len(), true);
            drawn.draw();
            if !thought_settles_in_resize {
                let mut answering = (*message(false)).clone();
                answering.row_id = "answer".into();
                answering.kind = RowKind::AssistantMessage;
                answering.streaming = false;
                answering.text = answer.clone();
                let mut settled = (*thinking_row(&thought, false)).clone();
                settled.elapsed_ms = Some(1_900);
                show(
                    &mut drawn,
                    vec![std::sync::Arc::new(answering), std::sync::Arc::new(settled)],
                );
            }
            for _ in 0..40 {
                drawn.draw();
            }
            let transcript = drawn.transcript();
            assert_eq!(
                transcript
                    .lines()
                    .filter(|row| row.contains("Thought for"))
                    .count(),
                1,
                "{sizes:?} settle={thought_settles_in_resize}: the footer shows {} times: {transcript}",
                transcript
                    .lines()
                    .filter(|row| row.contains("Thought for"))
                    .count()
            );
            for n in 0..30u32 {
                let needle = format!("fn behind_{n}()");
                assert_eq!(
                    transcript.matches(&needle).count(),
                    1,
                    "{sizes:?} settle={thought_settles_in_resize}: {needle} appears {} times: {transcript}",
                    transcript.matches(&needle).count()
                );
            }
        }
    }
}

#[test]
pub(super) fn a_settled_fence_thought_needs_no_second_copy_of_its_body() {
    let mut drawn = Drawn::new((60, 24), Some(0), true);
    drawn.app.thinking_detail = Detail::Expanded;
    let mut text = "```rust\n".to_owned();
    for n in 0..30u32 {
        text.push_str(&format!("fn work_{n}() {{ step({n}); }}\n"));
    }
    for end in [
        text.len() / 3,
        text.len() / 2,
        text.len() * 2 / 3,
        text.len(),
    ] {
        let mut end = end;
        while !text.is_char_boundary(end) {
            end += 1;
        }
        show(&mut drawn, vec![thinking_row(&text[..end], true)]);
    }
    text.push_str("```\n");
    text.push_str("after the fence.\n");
    show(&mut drawn, vec![thinking_row(&text, true)]);
    show(&mut drawn, vec![thinking_row(&text, false)]);
    drawn.draw();
    let transcript = drawn.transcript();
    for n in 0..30u32 {
        let needle = format!("fn work_{n}()");
        let count = transcript.matches(&needle).count();
        assert_eq!(count, 1, "work_{n} appears {count} times: {transcript}");
    }
    assert_eq!(
        transcript.matches("after the fence.").count(),
        1,
        "the text after the fence shows once: {transcript}"
    );
    assert!(
        !transcript.contains("    after the fence."),
        "the text after the fence must not render as fence body: {transcript}"
    );
}

#[test]
pub(super) fn streaming_thought_frames_cost_the_new_bytes_only() {
    use crate::sanitize::take_sanitized_bytes;
    use crate::ui::transcript::split::take_scanned_bytes;
    use crate::ui::transcript::stream::{hashed_bytes, take_batch_source_bytes};

    #[derive(Debug)]
    struct Cost {
        scan: usize,
        sanitize: usize,
        hash: usize,
        source: usize,
        assembly: usize,
    }

    pub(super) fn measure(paras: usize, append: bool) -> Cost {
        measure_with_fence(paras, 0, append)
    }

    pub(super) fn measure_with_fence(paras: usize, fence_prefix: usize, append: bool) -> Cost {
        let mut drawn = Drawn::new((60, 24), Some(0), true);
        drawn.app.thinking_detail = Detail::Expanded;
        let mut text = String::new();
        for n in 1..=paras {
            text.push_str(&format!("committed paragraph {n}.\n\n"));
        }
        text.push_str("```rust\n");
        for end in [text.len() / 2, text.len()] {
            show(&mut drawn, vec![thinking_row(&text[..end], true)]);
        }
        for n in 0..fence_prefix {
            text.push_str(&format!("fn committed_{n:03}() {{ initial({n:03}); }}\n"));
            show(&mut drawn, vec![thinking_row(&text, true)]);
        }
        let mut before = String::new();
        for _ in 0..60 {
            drawn.draw();
            let now = drawn.transcript();
            if now == before {
                break;
            }
            before = now;
        }
        take_scanned_bytes();
        take_sanitized_bytes();
        take_batch_source_bytes();
        let _ = take_thought_assembly_bytes();
        let before_hash = hashed_bytes();
        for n in 0..10u32 {
            if append {
                text.push_str(&format!("fn line_{n}() {{ step({n}); }}\n"));
            }
            show(&mut drawn, vec![thinking_row(&text, true)]);
            drawn.draw();
        }
        Cost {
            scan: take_scanned_bytes(),
            sanitize: take_sanitized_bytes(),
            hash: hashed_bytes().saturating_sub(before_hash),
            source: take_batch_source_bytes(),
            assembly: take_thought_assembly_bytes(),
        }
    }

    for (name, append) in [("redrawn", false), ("appended", true)] {
        let short = measure(2, append);
        let long = measure(120, append);
        for (stage, a, b) in [
            ("scan", short.scan, long.scan),
            ("sanitize", short.sanitize, long.sanitize),
            ("hash", short.hash, long.hash),
            ("batch source", short.source, long.source),
            ("assembly", short.assembly, long.assembly),
        ] {
            assert_eq!(
                a, b,
                "{name}: {stage} cost must not grow with the committed prefix: short={a} long={b}"
            );
        }
        if !append {
            assert_eq!(
                short.scan + short.sanitize + short.hash,
                0,
                "{name}: an unchanged frame must scan, sanitize and hash nothing: {short:?}"
            );
        }
    }

    for (stage, a, b) in {
        let short = measure_with_fence(2, 4, true);
        let long = measure_with_fence(2, 200, true);
        [
            ("scan", short.scan, long.scan),
            ("sanitize", short.sanitize, long.sanitize),
            ("hash", short.hash, long.hash),
            ("batch source", short.source, long.source),
            ("assembly", short.assembly, long.assembly),
        ]
    } {
        assert_eq!(
            a, b,
            "fenced: {stage} cost must not grow with the committed fence body: short={a} long={b}"
        );
    }
}

#[test]
pub(super) fn blank_fence_lines_survive_resizes_without_duplication() {
    for sizes in [
        [(30u16, 24u16), (70u16, 24u16)],
        [(70u16, 24u16), (30u16, 24u16)],
    ] {
        let mut drawn = Drawn::new(sizes[0], Some(0), true);
        drawn.app.thinking_detail = Detail::Expanded;
        let text = "```rust\nfn first() {}\n\nfn second() {}\n";
        show(&mut drawn, vec![thinking_row(text, true)]);
        for size in [sizes[1], sizes[0]] {
            drawn.size = size;
            drawn.emu = crate::ui::render::testterm::Emu::new(size.0 as usize, size.1 as usize);
            drawn.screen = Screen::new(size, true);
            drawn.app.reflow_requested = true;
            let _ = drawn.app.take_reflow_request();
            let rows = drawn.app.reflow_history(size.0 as usize);
            let frame = drawn.app.frame(drawn.size);
            let wanted = drawn.screen.wanted_for(drawn.size, frame.live.len());
            let mut bytes = drawn.screen.rewrite(drawn.size, &rows, wanted);
            bytes.extend(drawn.screen.render(&frame, drawn.size));
            drawn.emu.feed(&bytes);
            drawn.draw();
        }
        let mut closed = text.to_owned();
        closed.push_str("```\n");
        show(&mut drawn, vec![thinking_row(&closed, true)]);
        show(&mut drawn, vec![thinking_row(&closed, false)]);
        drawn.draw();
        let transcript = drawn.transcript();
        for needle in ["fn first()", "fn second()"] {
            assert_eq!(
                transcript.matches(needle).count(),
                1,
                "{sizes:?}: {needle} count wrong: {transcript}"
            );
        }
        let first = transcript.find("fn first()").unwrap();
        let second = transcript.find("fn second()").unwrap();
        assert!(first < second, "order broken: {transcript}");
    }
}

pub(super) fn project_thinking(
    projection: &mut crate::projection::Projection,
    deltas: &[&str],
    tail: Option<&str>,
    characters: &mut u64,
) {
    use serde_json::json;
    for (index, delta) in deltas.iter().enumerate() {
        let sequence = index as u64 + 1;
        projection.apply(
            "main",
            &serde_json::from_value(json!({
                "id": format!("thought-{sequence}"), "sequence": sequence, "create_at": 100,
                "type": "step", "name": "thinking",
                "data": {"turn_id": "t1", "request_id": "r1", "delta": delta},
            }))
            .unwrap(),
        );
        *characters += delta.chars().count() as u64;
    }
    if let Some(tail) = tail {
        projection.progress(
            &serde_json::from_value(json!({
                "sessionId": "s1", "branchId": "main", "requestId": "r1",
                "text": "", "textOffset": 0,
                "thinking": tail, "thinkingOffset": characters,
                "thinkingStartedAt": 100,
            }))
            .unwrap(),
        );
    }
}

pub(super) fn settle_thinking(projection: &mut crate::projection::Projection) {
    use serde_json::json;
    projection.apply(
        "main",
        &serde_json::from_value(json!({
            "sequence": 9, "create_at": 1600, "type": "step", "name": "model-output-end",
            "data": {"turn_id": "t1", "request_id": "r1", "status": "cancelled",
                "reason": "cancelled"},
        }))
        .unwrap(),
    );
}

#[test]
pub(super) fn settling_a_thought_drops_progress_the_written_text_never_carried() {
    use crate::projection::Projection;

    for tail in ["丙", "丙\n\n丁"] {
        let mut drawn = Drawn::new((72, 20), Some(0), true);
        drawn.app.thinking_detail = Detail::Expanded;
        let mut projection = Projection::default();
        let mut characters = 0u64;
        project_thinking(&mut projection, &["甲\n\n乙\n\n"], None, &mut characters);
        show(&mut drawn, projection.snapshot().rows);
        project_thinking(&mut projection, &[], Some(tail), &mut characters);
        show(&mut drawn, projection.snapshot().rows);
        let transcript = drawn.transcript();
        assert!(transcript.contains('甲'), "{tail:?}: {transcript}");
        assert!(transcript.contains('丙'), "{tail:?}: {transcript}");
        assert!(transcript.contains('乙'), "{tail:?}: {transcript}");
        assert!(
            transcript.lines().any(|row| {
                let row = row.trim_start();
                row.starts_with('│') && row.contains('甲')
            }),
            "{tail:?}: the streaming thought draws its rail: {transcript}"
        );
        settle_thinking(&mut projection);
        show(&mut drawn, projection.snapshot().rows);
        for _ in 0..2 {
            drawn.draw();
        }
        let transcript = drawn.transcript();
        for needle in ['甲', '乙'] {
            assert_eq!(
                transcript.matches(needle).count(),
                1,
                "{tail:?}: {needle} must be written exactly once: {transcript}"
            );
        }
        assert_eq!(
            transcript.matches("Thought for").count(),
            1,
            "{tail:?}: one footer: {transcript}"
        );
        if tail == "丙" {
            assert!(
                !transcript.contains('丙'),
                "{tail:?}: retracted progress must not reach scrollback: {transcript}"
            );
        } else {
            assert_eq!(
                transcript.matches('丙').count(),
                1,
                "{tail:?}: the committed copy survives the settlement: {transcript}"
            );
        }
        assert!(
            !transcript.contains('丁'),
            "{tail:?}: retracted progress must not reach scrollback: {transcript}"
        );
        assert!(
            transcript.lines().any(|row| {
                let row = row.trim_start();
                row.starts_with('│') && row.contains('甲')
            }),
            "{tail:?}: the settled thought keeps drawing its rail: {transcript}"
        );
        for cols in [54u16, 96] {
            drawn.size = (cols, 20);
            drawn.emu = crate::ui::render::testterm::Emu::new(cols as usize, 20);
            drawn.screen = Screen::new((cols, 20), true);
            drawn.app.reflow_requested = true;
            let _ = drawn.app.take_reflow_request();
            let rows = drawn.app.reflow_history(cols as usize);
            let frame = drawn.app.frame(drawn.size);
            let wanted = drawn.screen.wanted_for(drawn.size, frame.live.len());
            let mut bytes = drawn.screen.rewrite(drawn.size, &rows, wanted);
            bytes.extend(drawn.screen.render(&frame, drawn.size));
            drawn.emu.feed(&bytes);
            drawn.draw();
            let transcript = drawn.transcript();
            assert!(
                transcript.lines().any(|row| {
                    let row = row.trim_start();
                    row.starts_with('│') && row.contains('甲')
                }),
                "{tail:?} at {cols} cols: the reflow redraws the rail: {transcript}"
            );
            assert_eq!(
                transcript.matches("Thought for").count(),
                1,
                "{tail:?} at {cols} cols: one footer: {transcript}"
            );
            assert!(
                !transcript.contains('丁'),
                "{tail:?} at {cols} cols: the retracted tail must not come back: {transcript}"
            );
            if tail == "丙" {
                assert!(
                    !transcript.contains('丙'),
                    "{tail:?} at {cols} cols: retracted progress stays out of scrollback: {transcript}"
                );
            } else {
                assert_eq!(
                    transcript.matches('丙').count(),
                    1,
                    "{tail:?} at {cols} cols: the committed copy survives the rewrite: {transcript}"
                );
            }
        }
    }
}

mod fullscreen_draw {
    use super::*;
    use crate::ui::render::testterm::Emu;
    use crate::ui::terminal::{MouseEvent, MouseKind};
    use crate::ui::theme::{Appearance, ColorMode};
    use crate::ui::transcript::tool_group::LAYOUTS;

    fn tools(count: usize, running: bool) -> Rendered {
        resumed(tool_calls(count, running), running)
    }

    fn tool_calls(count: usize, running: bool) -> Vec<std::sync::Arc<ViewRow>> {
        (0..count)
            .map(|i| {
                let mut row = (*message(false)).clone();
                row.row_id = format!("tool-{i}");
                row.kind = RowKind::ToolCall;
                row.text.clear();
                row.call_id = Some(format!("call-{i}"));
                row.batch = Some("request".into());
                row.tool_name = Some("exec".into());
                row.tool_input =
                    Some(serde_json::json!({"command": format!("echo command-{i:02}")}));
                row.pending = running && i + 1 == count;
                row.result_text = Some(
                    (0..8)
                        .map(|j| format!("result-{i:02}-{j} 界"))
                        .collect::<Vec<_>>()
                        .join("\n"),
                );
                std::sync::Arc::new(row)
            })
            .collect()
    }

    fn resumed(rows: Vec<std::sync::Arc<ViewRow>>, running: bool) -> Rendered {
        let mut ui = Rendered::new((120, 40), true);
        ui.app
            .switch_session("s1".into(), crate::model::session::SwitchKind::Resumed);
        ui.app.tool_detail = Detail::Expanded;
        ui.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
            session_id: "s1".into(),
            rows,
            focus: "main".into(),
            running,
            history_complete: true,
            ..ViewSnapshot::default()
        })));
        ui
    }

    fn mouse(ui: &mut Rendered, kind: MouseKind, row: u16) -> MouseOutcome {
        mouse_at(ui, kind, 8, row)
    }

    fn mouse_at(ui: &mut Rendered, kind: MouseKind, column: u16, row: u16) -> MouseOutcome {
        ui.full
            .as_mut()
            .unwrap()
            .mouse(MouseEvent { kind, column, row }, &ui.app)
    }

    fn header(ui: &Rendered, label: &str) -> u16 {
        ui.screen_rows()
            .iter()
            .position(|s| s.contains(label))
            .unwrap_or_else(|| panic!("missing {label} in {:?}", ui.screen_rows())) as u16
    }

    fn wrapped_tools() -> Vec<std::sync::Arc<ViewRow>> {
        let mut rows = tool_calls(6, false);
        for row in &mut rows {
            std::sync::Arc::make_mut(row).result_text = Some("abcde ".repeat(210));
        }
        rows
    }

    fn answer_below_tools() -> Rendered {
        let mut rows = wrapped_tools();
        let mut answer = (*message(false)).clone();
        answer.kind = RowKind::AssistantMessage;
        answer.text = (0..73)
            .map(|i| format!("after-{i:03}"))
            .collect::<Vec<_>>()
            .join("  \n");
        rows.push(std::sync::Arc::new(answer));
        let mut ui = resumed(rows, false);
        ui.draw();
        ui
    }

    #[test]
    fn dragging_above_an_answer_copies_the_selected_lines_after_wrapped_tools() {
        let mut ui = answer_below_tools();
        let row = header(&ui, "after-054");
        mouse_at(&mut ui, MouseKind::Press, 20, row);
        for column in (0..14).rev() {
            mouse_at(&mut ui, MouseKind::Drag, column, 0);
            ui.draw();
        }
        let first = ui.emu.row(0);
        let MouseOutcome::Copy(text) = mouse_at(&mut ui, MouseKind::Release, 0, 0) else {
            panic!("expected a transcript selection");
        };
        assert!(first.contains("after-028"), "{first:?}");
        let expected = (28..=54)
            .map(|i| format!("after-{i:03}"))
            .collect::<Vec<_>>();
        assert_eq!(text.lines().map(str::trim).collect::<Vec<_>>(), expected);
    }

    #[test]
    fn moving_the_thumb_sideways_above_wrapped_tools_keeps_the_same_top_row() {
        let mut ui = answer_below_tools();
        mouse_at(&mut ui, MouseKind::Press, 119, 30);
        for row in (26..30).rev() {
            mouse_at(&mut ui, MouseKind::Drag, 119, row);
            ui.draw();
        }
        let first = ui.emu.row(0);
        mouse_at(&mut ui, MouseKind::Drag, 118, 26);
        ui.draw();
        assert_eq!(ui.emu.row(0), first);
        assert!(first.contains("after-022"), "{first:?}");
    }

    #[test]
    fn loading_earlier_wrapped_tools_keeps_the_previous_first_message_in_view() {
        let mut rows = older_rows(90);
        rows.extend(wrapped_tools());
        rows.extend(window_rows(100));
        let mut ui = resumed(rows, false);
        ui.draw();
        ui.full.as_mut().unwrap().scroll_to_top();
        ui.draw();
        header(&ui, "ask 0");
        assert_eq!(mouse(&mut ui, MouseKind::WheelUp, 0), MouseOutcome::Earlier);
        ui.app.show_earlier(false);
        let frame = ui.app.frame(ui.size);
        let jump = ui.app.jump.take().unwrap();
        assert!(matches!(jump, Jump::Before(_)));
        let full = ui.full.as_mut().unwrap();
        apply_jump(full, &ui.app, jump);
        ui.emu
            .feed(&full.render(&frame, ui.size, &ui.app.palette, &ui.app));
        assert_eq!(header(&ui, "ask 0"), 32);
    }

    #[test]
    fn one_layout_covers_the_visible_group_and_its_interactions() {
        for running in [false, true] {
            let mut ui = tools(6, running);
            LAYOUTS.set(0);
            ui.draw();
            assert_eq!(LAYOUTS.replace(0), 1, "opening, running={running}");
            if !running {
                let index = ui
                    .app
                    .active_history()
                    .iter()
                    .position(|block| matches!(block, Block::ToolGroup(_)))
                    .unwrap();
                let id = ui.app.dropped + index;
                ui.app.mark_rewritten(id);
                ui.app.mark_rewritten(id);
                ui.draw();
                assert_eq!(LAYOUTS.replace(0), 1, "redrawing a rewritten group");
            }
            let y = header(&ui, "command-04");
            for kind in [
                MouseKind::Move,
                MouseKind::Press,
                MouseKind::Release,
                MouseKind::WheelUp,
            ] {
                assert_ne!(mouse(&mut ui, kind, y), MouseOutcome::Ignored);
                ui.draw();
                let count = LAYOUTS.replace(0);
                assert!(count <= 1, "{kind:?}, running={running}: {count}");
            }
            let body = header(&ui, "result-04-0");
            mouse(&mut ui, MouseKind::Press, body);
            ui.draw();
            assert!(LAYOUTS.replace(0) <= 1);
            mouse(&mut ui, MouseKind::Release, body);
            if !running {
                ui.app
                    .record(Block::Assistant("after tools  \n".repeat(100)));
                ui.full.as_mut().unwrap().follow();
                ui.draw();
                LAYOUTS.set(0);
                ui.full.as_mut().unwrap().focus_older(&ui.app);
                assert!(ui.full.as_ref().unwrap().focused_tool().is_some());
                ui.draw();
                assert_eq!(LAYOUTS.replace(0), 1, "returning to an evicted group");
            }
        }
    }

    #[test]
    fn scrolling_after_tool_reflow_targets_the_visible_header() {
        for running in [false, true] {
            let mut ui = tools(7, running);
            ui.app.palette =
                Theme::named("monokai-dark", ColorMode::TrueColor, Appearance::Dark, None).palette;
            ui.app.theme_context = Some(ThemeContext {
                mode: ColorMode::TrueColor,
                appearance: Appearance::Dark,
                background: None,
                active: "monokai-dark".into(),
            });
            let mut snapshot = ui.app.snapshot.as_ref().unwrap().clone();
            let long = std::sync::Arc::make_mut(&mut snapshot.rows[4]);
            long.result_text = Some("wide 界 ".repeat(27));
            ui.app.apply(Update::Snapshot(Box::new(snapshot)));
            for step in 0..4 {
                if step == 2 {
                    ui.size.0 = 44;
                    ui.emu = Emu::new(44, 40);
                    ui.app.request_reflow();
                }
                if step == 3 {
                    let before = ui.app.palette.text.clone();
                    ui.app.paint_theme("system");
                    assert_ne!(before, ui.app.palette.text);
                    if running {
                        let mut snapshot = ui.app.snapshot.as_ref().unwrap().clone();
                        let last = std::sync::Arc::make_mut(snapshot.rows.last_mut().unwrap());
                        last.result_text = Some("updated output\nnew line".into());
                        ui.app.apply(Update::Snapshot(Box::new(snapshot)));
                    }
                }
                ui.full.as_mut().unwrap().follow();
                ui.draw();
                mouse(&mut ui, MouseKind::WheelUp, 4);
                ui.draw();
                if step == 3 && running {
                    header(&ui, "updated output");
                }
                let y = header(&ui, "command-05");
                mouse(&mut ui, MouseKind::Press, y);
                let MouseOutcome::Click { block, row } = mouse(&mut ui, MouseKind::Release, y)
                else {
                    panic!("expected a clickable header at {y}");
                };
                assert!(ui.app.click(block, row, ui.size.0.into()));
                ui.draw();
                assert_eq!(
                    ui.screen_rows().iter().any(|s| s.contains("result-05-0")),
                    step % 2 == 1
                );
            }
        }
    }

    #[test]
    fn scrolling_open_tools_matches_every_cell_of_a_full_redraw() {
        for running in [false, true] {
            let mut ui = tools(7, running);
            ui.app.run_started = None;
            ui.draw();
            let y = header(&ui, "command-05");
            mouse(&mut ui, MouseKind::Move, y);
            ui.draw();
            let bottom = ui.screen_rows();
            let mut reached_top = false;
            for delta in [
                -1i32, 1, -4, 3, -6, -10, -12, -8, -8, -10, 5, 10, 12, 9, 7, 8, 10,
            ] {
                let kind = if delta < 0 {
                    MouseKind::WheelUp
                } else {
                    MouseKind::WheelDown
                };
                for _ in 0..delta.unsigned_abs() {
                    mouse(&mut ui, kind, y);
                }
                let full = ui.full.as_mut().unwrap();
                let frame = ui.app.frame(ui.size);
                let bytes = full.render(&frame, ui.size, &ui.app.palette, &ui.app);
                ui.emu.feed(&bytes);
                reached_top |= full.at_top();
                let patch = String::from_utf8_lossy(&bytes);
                if !bytes.is_empty() {
                    assert!(
                        patch.contains(if delta < 0 { "\x1bM" } else { "\n" }),
                        "{patch:?}"
                    );
                    assert!(patch.contains("\x1b[0m\x1b[1;"));
                }
                if delta.abs() == 1 {
                    assert!((1..800).contains(&bytes.len()), "{} bytes", bytes.len());
                }
                full.invalidate();
                let mut fresh = Emu::new(120, 40);
                fresh.feed(&full.render(&frame, ui.size, &ui.app.palette, &ui.app));
                assert_eq!(ui.emu.screen, fresh.screen);
                assert_eq!(ui.emu.styles, fresh.styles);
                assert_eq!(
                    (ui.emu.cx, ui.emu.cy, ui.emu.cursor_visible),
                    (fresh.cx, fresh.cy, fresh.cursor_visible)
                );
            }
            assert!(reached_top);
            assert_eq!(ui.screen_rows(), bottom);
        }
    }
}
