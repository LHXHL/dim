use super::*;

#[test]
pub(super) fn a_settled_fence_keeps_the_durable_fragment_of_an_unfinished_line() {
    use crate::projection::Projection;

    let mut drawn = Drawn::new((72, 20), Some(0), true);
    drawn.app.thinking_detail = Detail::Expanded;
    let mut projection = Projection::default();
    let mut characters = 0u64;
    let mut durable = String::from("```rust\n");
    for n in 0..30 {
        durable.push_str(&format!("fn fence_line_{n:02}() {{ step({n}); }}\n"));
    }
    durable.push_str("let durable_fragment");
    project_thinking(&mut projection, &[&durable], None, &mut characters);
    show(&mut drawn, projection.snapshot().rows);
    project_thinking(
        &mut projection,
        &[],
        Some(" = WITHDRAWN;\n"),
        &mut characters,
    );
    show(&mut drawn, projection.snapshot().rows);
    for _ in 0..3 {
        drawn.draw();
    }
    settle_thinking(&mut projection);
    show(&mut drawn, projection.snapshot().rows);
    for _ in 0..2 {
        drawn.draw();
    }
    let transcript = drawn.transcript();
    assert_eq!(
        transcript.matches("durable_fragment").count(),
        1,
        "the durable fragment of the unfinished line prints exactly once: {transcript}"
    );
    assert!(
        !transcript.contains("WITHDRAWN"),
        "the progress-only suffix never reaches scrollback: {transcript}"
    );
    for needle in ["fn fence_line_00()", "fn fence_line_29()"] {
        assert_eq!(
            transcript.matches(needle).count(),
            1,
            "{needle}: a committed fence line must not be replayed: {transcript}"
        );
    }
    for n in 0..30 {
        assert_eq!(
            transcript
                .matches(&format!("fn fence_line_{n:02}()"))
                .count(),
            1,
            "fence line {n} exactly once: {transcript}"
        );
    }
    assert_eq!(
        transcript.matches("Thought for").count(),
        1,
        "one footer: {transcript}"
    );
    assert!(
        transcript.lines().any(|row| {
            let row = row.trim_start();
            row.starts_with('│') && row.contains("fn fence_line_00()")
        }),
        "the settled fence thought draws its rail: {transcript}"
    );
}

#[test]
pub(super) fn a_reidentified_thought_adopts_its_first_delta_without_replaying() {
    use crate::projection::Projection;

    let mut drawn = Drawn::new((72, 20), Some(0), true);
    drawn.app.thinking_detail = Detail::Expanded;
    let mut projection = Projection::default();
    let mut characters = 0u64;
    project_thinking(
        &mut projection,
        &[],
        Some("```rust\nalpha()\nbeta()\ngamma()\ndelta_progress_line\n"),
        &mut characters,
    );
    show(&mut drawn, projection.snapshot().rows);
    for _ in 0..3 {
        drawn.draw();
    }
    project_thinking(
        &mut projection,
        &["```rust\nalpha()\nbeta()\ngamma()\ndelta_durable_rep"],
        None,
        &mut characters,
    );
    show(&mut drawn, projection.snapshot().rows);
    project_thinking(
        &mut projection,
        &["lacement fills\ntail more"],
        None,
        &mut characters,
    );
    show(&mut drawn, projection.snapshot().rows);
    settle_thinking(&mut projection);
    show(&mut drawn, projection.snapshot().rows);
    for _ in 0..2 {
        drawn.draw();
    }
    let transcript = drawn.transcript();
    for needle in ["alpha()", "beta()", "gamma()"] {
        assert_eq!(
            transcript.matches(needle).count(),
            1,
            "{needle}: a committed fence line must not be replayed by the re-identification: {transcript}"
        );
    }
    assert!(
        !transcript.contains("delta_progress_line"),
        "the divergent progress line never reaches scrollback: {transcript}"
    );
    assert_eq!(
        transcript
            .matches("delta_durable_replacement fills")
            .count(),
        1,
        "the durable youngest line prints exactly once: {transcript}"
    );
    assert_eq!(
        transcript.matches("Thought for").count(),
        1,
        "one footer: {transcript}"
    );
}

#[test]
pub(super) fn a_deep_retraction_restarts_without_displacing_committed_rows() {
    use crate::projection::Projection;

    let mut drawn = Drawn::new((72, 20), Some(0), true);
    drawn.app.thinking_detail = Detail::Expanded;
    let mut projection = Projection::default();
    let mut characters = 0u64;
    project_thinking(
        &mut projection,
        &[],
        Some("weighing the options.\n\nprogress fills tail\n\nmore"),
        &mut characters,
    );
    show(&mut drawn, projection.snapshot().rows);
    for _ in 0..3 {
        drawn.draw();
    }
    project_thinking(
        &mut projection,
        &["weighing the options.\n\nstill"],
        None,
        &mut characters,
    );
    show(&mut drawn, projection.snapshot().rows);
    project_thinking(
        &mut projection,
        &[" weighing? yes.\n\nfinal answer."],
        None,
        &mut characters,
    );
    show(&mut drawn, projection.snapshot().rows);
    settle_thinking(&mut projection);
    show(&mut drawn, projection.snapshot().rows);
    for _ in 0..2 {
        drawn.draw();
    }
    let transcript = drawn.transcript();
    for line in transcript.lines() {
        assert!(
            !(line.contains("weighing? yes.") && !line.contains("still")),
            "the displaced fragment must never print as a row of its own: {line:?}"
        );
    }
    assert_eq!(
        transcript.matches("weighing the options.").count(),
        1,
        "the unchanged committed paragraph must print exactly once: {transcript}"
    );
    assert_eq!(
        transcript.matches("still weighing? yes.").count(),
        1,
        "the durable continuation prints exactly once, whole: {transcript}"
    );
    assert_eq!(
        transcript.matches("final answer.").count(),
        1,
        "the durable tail prints exactly once: {transcript}"
    );
    assert_eq!(
        transcript.matches("progress fills tail").count(),
        1,
        "the retracted progress stays as the one copy scrollback already holds: {transcript}"
    );
    assert_eq!(
        transcript.matches("Thought for").count(),
        1,
        "one footer: {transcript}"
    );
}

#[test]
pub(super) fn a_rewrite_inside_the_first_block_restarts_wholesale_without_midline_fragments() {
    use crate::projection::Projection;

    let mut drawn = Drawn::new((72, 20), Some(0), true);
    drawn.app.thinking_detail = Detail::Expanded;
    let mut projection = Projection::default();
    let mut characters = 0u64;
    project_thinking(
        &mut projection,
        &[],
        Some("weighing the early options.\n\nsecond stays.\n\nunfinished"),
        &mut characters,
    );
    show(&mut drawn, projection.snapshot().rows);
    for _ in 0..3 {
        drawn.draw();
    }
    project_thinking(
        &mut projection,
        &["weighing the final options.\n\nsecond stays.\n\nsettled tail."],
        None,
        &mut characters,
    );
    show(&mut drawn, projection.snapshot().rows);
    settle_thinking(&mut projection);
    show(&mut drawn, projection.snapshot().rows);
    for _ in 0..2 {
        drawn.draw();
    }
    let transcript = drawn.transcript();
    for line in transcript.lines() {
        assert!(
            !(line.contains("final options") && !line.contains("weighing the final options.")),
            "no fragment of the rewritten first line ever stands alone: {line:?}"
        );
    }
    assert_eq!(
        transcript.matches("weighing the final options.").count(),
        1,
        "the rewritten first block re-prints whole, exactly once: {transcript}"
    );
    assert_eq!(
        transcript.matches("weighing the early options.").count(),
        1,
        "the superseded first line stays as the one copy scrollback holds: {transcript}"
    );
    assert_eq!(
        transcript.matches("second stays.").count(),
        2,
        "the wholesale restart re-prints the unchanged paragraph whole, exactly once more: {transcript}"
    );
    assert_eq!(
        transcript.matches("settled tail.").count(),
        1,
        "the durable tail prints exactly once: {transcript}"
    );
    assert_eq!(
        transcript.matches("Thought for").count(),
        1,
        "one footer: {transcript}"
    );
}

#[test]
pub(super) fn a_rewrite_inside_an_open_fence_resumes_after_the_shared_lines() {
    use crate::projection::Projection;

    let mut drawn = Drawn::new((72, 20), Some(0), true);
    drawn.app.thinking_detail = Detail::Expanded;
    let mut projection = Projection::default();
    let mut characters = 0u64;
    project_thinking(
        &mut projection,
        &[],
        Some("before the fence.\n\n```rust\nfn alpha() {}\nfn beta() {}\nfn gamma() {}\n"),
        &mut characters,
    );
    show(&mut drawn, projection.snapshot().rows);
    for _ in 0..3 {
        drawn.draw();
    }
    project_thinking(
        &mut projection,
        &[
            "before the fence.\n\n```rust\nfn alpha() {}\nfn beta_revised() {}\nfn gamma_revised() {}\n```\n\nafter the fence.",
        ],
        None,
        &mut characters,
    );
    show(&mut drawn, projection.snapshot().rows);
    settle_thinking(&mut projection);
    show(&mut drawn, projection.snapshot().rows);
    for _ in 0..2 {
        drawn.draw();
    }
    let transcript = drawn.transcript();
    for line in transcript.lines() {
        assert!(
            !(line.contains("revised") && !line.contains("fn")),
            "no fragment of a rewritten code line ever stands alone: {line:?}"
        );
    }
    assert_eq!(
        transcript.matches("before the fence.").count(),
        1,
        "the paragraph before the fence must print exactly once: {transcript}"
    );
    assert_eq!(
        transcript.matches("fn alpha() {}").count(),
        1,
        "the shared fence line must print exactly once: {transcript}"
    );
    assert_eq!(
        transcript.matches("fn beta_revised() {}").count(),
        1,
        "the rewritten continuation prints exactly once, whole: {transcript}"
    );
    assert_eq!(
        transcript.matches("fn gamma_revised() {}").count(),
        1,
        "the regrown fence line prints exactly once: {transcript}"
    );
    assert_eq!(
        transcript.matches("after the fence.").count(),
        1,
        "the closing tail prints exactly once: {transcript}"
    );
    assert_eq!(
        transcript.matches("Thought for").count(),
        1,
        "one footer: {transcript}"
    );
}

#[test]
pub(super) fn a_settlement_frame_diverging_directly_resumes_at_the_shared_prefix() {
    use crate::projection::Projection;

    let mut drawn = Drawn::new((72, 20), Some(0), true);
    drawn.app.thinking_detail = Detail::Expanded;
    let mut projection = Projection::default();
    let mut characters = 0u64;
    project_thinking(
        &mut projection,
        &[],
        Some("shared opening.\n\nprogress middle.\n\nunfinished"),
        &mut characters,
    );
    show(&mut drawn, projection.snapshot().rows);
    for _ in 0..3 {
        drawn.draw();
    }
    project_thinking(
        &mut projection,
        &["shared opening.\n\nrevised continuation.\n\nsettled tail."],
        None,
        &mut characters,
    );
    settle_thinking(&mut projection);
    show(&mut drawn, projection.snapshot().rows);
    for _ in 0..2 {
        drawn.draw();
    }
    let transcript = drawn.transcript();
    for line in transcript.lines() {
        assert!(
            !(line.contains("continuation") && !line.contains("revised continuation.")),
            "no fragment of the rewritten continuation ever stands alone: {line:?}"
        );
    }
    assert_eq!(
        transcript.matches("shared opening.").count(),
        1,
        "the unchanged committed paragraph must print exactly once: {transcript}"
    );
    assert_eq!(
        transcript.matches("revised continuation.").count(),
        1,
        "the rewritten continuation prints exactly once, whole: {transcript}"
    );
    assert_eq!(
        transcript.matches("settled tail.").count(),
        1,
        "the settlement tail prints exactly once: {transcript}"
    );
    assert_eq!(
        transcript.matches("Thought for").count(),
        1,
        "one footer: {transcript}"
    );
}

#[test]
pub(super) fn a_settled_thought_keeps_the_bounded_notice_for_an_unfinished_diagram() {
    use crate::projection::Projection;
    use crate::ui::render::panel::strip_escapes;

    let mut drawn = Drawn::new((72, 20), Some(0), true);
    drawn.app.thinking_detail = Detail::Expanded;
    let mut projection = Projection::default();
    let mut characters = 0u64;
    project_thinking(
        &mut projection,
        &["Read callers.\n\n```mermaid\nflowchart LR\nA --> B\nB --> C"],
        None,
        &mut characters,
    );
    show(&mut drawn, projection.snapshot().rows);
    for _ in 0..3 {
        drawn.draw();
    }
    assert!(
        drawn
            .app
            .thoughts
            .values()
            .next()
            .is_some_and(|stream| stream.written > 0),
        "the paragraph ahead of the fence must be in scrollback"
    );
    settle_thinking(&mut projection);
    show(&mut drawn, projection.snapshot().rows);
    for _ in 0..2 {
        drawn.draw();
    }
    let visible = strip_escapes(&drawn.transcript());
    assert!(
        visible.contains("drawing diagram"),
        "the settled thought keeps the bounded notice: {visible}"
    );
    assert!(
        !visible.contains("flowchart LR") && !visible.contains("A --> B"),
        "the unfinished diagram source never becomes rows: {visible}"
    );
    assert_eq!(
        visible.matches("Thought for").count(),
        1,
        "one footer: {visible}"
    );
    for size in [(38u16, 20u16), (96, 20)] {
        resize_once(&mut drawn, size);
        let visible = strip_escapes(&drawn.transcript());
        assert!(
            visible.contains("drawing diagram"),
            "{size:?}: the reflow keeps the bounded notice: {visible}"
        );
        assert!(
            !visible.contains("flowchart LR"),
            "{size:?}: the reflow never renders the diagram source: {visible}"
        );
        assert_eq!(
            visible.matches("Thought for").count(),
            1,
            "{size:?}: one footer across the reflow: {visible}"
        );
    }
}

#[test]
pub(super) fn a_thought_with_no_written_rows_keeps_the_bounded_notice_for_an_unfinished_diagram() {
    use crate::projection::Projection;
    use crate::ui::render::panel::strip_escapes;

    for fullscreen in [false, true] {
        let mut drawn = Drawn::new((72, 20), Some(0), true);
        drawn.app.set_fullscreen(fullscreen);
        drawn.app.thinking_detail = Detail::Expanded;
        let mut projection = Projection::default();
        let mut characters = 0u64;
        project_thinking(
            &mut projection,
            &["```mermaid\nflowchart LR\nA --> B"],
            None,
            &mut characters,
        );
        show(&mut drawn, projection.snapshot().rows);
        for _ in 0..3 {
            drawn.draw();
        }
        if !fullscreen {
            assert!(
                drawn
                    .app
                    .thoughts
                    .values()
                    .all(|stream| stream.written == 0),
                "nothing may commit while only the diagram streams"
            );
        }
        settle_thinking(&mut projection);
        show(&mut drawn, projection.snapshot().rows);
        for _ in 0..2 {
            drawn.draw();
        }
        let visible = strip_escapes(&drawn.transcript());
        assert!(
            visible.contains("drawing diagram"),
            "fullscreen={fullscreen}: the settlement keeps the bounded notice: {visible}"
        );
        assert!(
            !visible.contains("flowchart LR") && !visible.contains("A --> B"),
            "fullscreen={fullscreen}: no diagram source rows: {visible}"
        );
        assert_eq!(
            visible.matches("Thought for").count(),
            1,
            "fullscreen={fullscreen}: one footer: {visible}"
        );
    }
}

#[test]
pub(super) fn a_deep_retraction_keeps_its_text_whole_across_narrow_and_wide_reflows() {
    use crate::projection::Projection;

    let mut drawn = Drawn::new((72, 20), Some(0), true);
    drawn.app.thinking_detail = Detail::Expanded;
    let mut projection = Projection::default();
    let mut characters = 0u64;
    project_thinking(
        &mut projection,
        &[],
        Some("weighing the options.\n\nprogress fills tail\n\nmore"),
        &mut characters,
    );
    show(&mut drawn, projection.snapshot().rows);
    for _ in 0..3 {
        drawn.draw();
    }
    project_thinking(
        &mut projection,
        &["weighing the options.\n\nstill"],
        None,
        &mut characters,
    );
    show(&mut drawn, projection.snapshot().rows);
    project_thinking(
        &mut projection,
        &[" weighing? yes.\n\nfinal answer."],
        None,
        &mut characters,
    );
    show(&mut drawn, projection.snapshot().rows);
    settle_thinking(&mut projection);
    show(&mut drawn, projection.snapshot().rows);
    for _ in 0..2 {
        drawn.draw();
    }
    for size in [(54u16, 20u16), (96, 20)] {
        resize_once(&mut drawn, size);
        let transcript = drawn.transcript();
        for line in transcript.lines() {
            assert!(
                !(line.contains("weighing? yes.") && !line.contains("still")),
                "{size:?}: no fragment of the rewritten line stands alone: {line:?}"
            );
        }
        assert_eq!(
            transcript.matches("weighing the options.").count(),
            1,
            "{size:?}: the shared paragraph once: {transcript}"
        );
        assert_eq!(
            transcript.matches("still weighing? yes.").count(),
            1,
            "{size:?}: the rewritten continuation once: {transcript}"
        );
        assert_eq!(
            transcript.matches("final answer.").count(),
            1,
            "{size:?}: the settlement tail once: {transcript}"
        );
        assert_eq!(
            transcript.matches("Thought for").count(),
            1,
            "{size:?}: one footer: {transcript}"
        );
    }
}
#[test]
pub(super) fn a_thought_with_empty_written_text_still_prints_its_footer_once() {
    use crate::projection::Projection;

    let mut drawn = Drawn::new((72, 20), Some(0), true);
    drawn.app.thinking_detail = Detail::Expanded;
    let mut projection = Projection::default();
    let mut characters = 0u64;
    project_thinking(
        &mut projection,
        &[],
        Some("progress ahead.\n\nmore"),
        &mut characters,
    );
    show(&mut drawn, projection.snapshot().rows);
    for _ in 0..3 {
        drawn.draw();
    }
    settle_thinking(&mut projection);
    show(&mut drawn, projection.snapshot().rows);
    for _ in 0..2 {
        drawn.draw();
    }
    let transcript = drawn.transcript();
    assert_eq!(
        transcript.matches("progress ahead.").count(),
        1,
        "the rows progress committed stay exactly once: {transcript}"
    );
    assert_eq!(
        transcript.matches("Thought for").count(),
        1,
        "an empty-written thought still prints its footer exactly once: {transcript}"
    );
}

#[test]
pub(super) fn an_unsignaled_shrink_restarts_the_input_state() {
    let mut stream = ThoughtStream {
        input: "sanitized tail".to_owned(),
        base: 42,
        raw_fed: 128,
        ..Default::default()
    };
    stream.sanitizer.extend(&mut stream.input, "more");
    stream.restart_input();
    assert!(
        stream.input.is_empty(),
        "the input rebuilds from the whole text: {:?}",
        stream.input
    );
    assert_eq!(stream.base, 0, "positions re-anchor at zero");
    assert_eq!(stream.raw_fed, 0, "nothing is fed anymore");
    assert!(
        stream.restart,
        "the next assembly must rebuild the history block whole"
    );
}

#[test]
pub(super) fn an_open_fence_keeps_only_the_uncommitted_tail_in_the_rolling_input() {
    pub(super) fn retained(committed_lines: usize) -> usize {
        let mut drawn = Drawn::new((60, 24), Some(0), true);
        drawn.app.thinking_detail = Detail::Expanded;
        let line = "fn committed_line_body() { step(); }\n";
        let mut text = String::from("```rust\n");
        let mut lines = 0usize;
        while lines < committed_lines {
            for _ in 0..50.min(committed_lines - lines) {
                text.push_str(line);
                lines += 1;
            }
            show(&mut drawn, vec![thinking_row(&text, true)]);
        }
        text.push_str("fn trailing_partial() { grow");
        show(&mut drawn, vec![thinking_row(&text, true)]);
        for _ in 0..8 {
            drawn.draw();
        }
        drawn
            .app
            .thoughts
            .get("thought")
            .expect("thought stream")
            .input
            .len()
    }
    let small = retained(4);
    let large = retained(4000);
    assert_eq!(
        small, large,
        "the retained input must not grow with the committed fence body: 4 lines={small} 4000 lines={large}",
    );
    assert!(small > 0, "the uncommitted tail must be retained: {small}");
}

#[test]
pub(super) fn a_fence_the_renderer_rejects_keeps_only_the_uncommitted_tail_in_the_rolling_input() {
    pub(super) fn retained(opener: &str, committed_lines: usize) -> usize {
        let mut drawn = Drawn::new((60, 24), Some(0), true);
        drawn.app.thinking_detail = Detail::Expanded;
        let mut text = String::from(opener);
        let mut lines = 0usize;
        while lines < committed_lines {
            for _ in 0..50.min(committed_lines - lines) {
                text.push_str("body paragraph.\n\n");
                lines += 1;
            }
            show(&mut drawn, vec![thinking_row(&text, true)]);
        }
        text.push_str("trailing tail");
        show(&mut drawn, vec![thinking_row(&text, true)]);
        for _ in 0..8 {
            drawn.draw();
        }
        drawn
            .app
            .thoughts
            .get("thought")
            .expect("thought stream")
            .input
            .len()
    }
    for opener in ["```rust`info\n", "\t```rust\n"] {
        let small = retained(opener, 4);
        let large = retained(opener, 4000);
        assert_eq!(
            small, large,
            "{opener:?}: the retained input must not grow with the body: 4 lines={small} 4000 lines={large}",
        );
        assert!(
            small > 0,
            "{opener:?}: the uncommitted tail must be retained: {small}"
        );
    }
}

#[test]
#[should_panic(expected = "shrank without a revision bump")]
pub(super) fn shrinking_text_without_a_revision_signal_is_a_contract_violation() {
    let mut drawn = Drawn::new((72, 20), Some(0), true);
    drawn.app.thinking_detail = Detail::Expanded;
    show(
        &mut drawn,
        vec![thinking_row("first paragraph\n\nsecond", true)],
    );
    show(&mut drawn, vec![thinking_row("first", true)]);
}

#[test]
pub(super) fn an_open_fence_resized_while_streaming_prints_every_line_once() {
    let mut drawn = Drawn::new((70, 24), Some(0), true);
    drawn.app.thinking_detail = Detail::Expanded;
    let mut text = String::from("```rust\n");
    for n in 0..20 {
        text.push_str(&format!("fn fence_line_{n:02}() {{ step({n}); }}\n"));
    }
    show(&mut drawn, vec![thinking_row(&text, true)]);
    for _ in 0..8 {
        drawn.draw();
    }
    text.push_str("fn after_resize() { tail");
    show(&mut drawn, vec![thinking_row(&text, true)]);
    for size in [(38u16, 24u16), (70, 24)] {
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
    text = text.trim_end().to_owned();
    text.push_str("\n```\n");
    show(&mut drawn, vec![thinking_row(&text, true)]);
    let mut settled = (*thinking_row(&text, false)).clone();
    settled.elapsed_ms = Some(1500);
    show(&mut drawn, vec![std::sync::Arc::new(settled)]);
    for _ in 0..2 {
        drawn.draw();
    }
    let transcript = drawn.transcript();
    let mut previous = 0;
    for n in 0..20 {
        let needle = format!("fn fence_line_{n:02}()");
        assert_eq!(
            transcript.matches(&needle).count(),
            1,
            "{needle} must appear exactly once: {transcript}"
        );
        let at = transcript.find(&needle).unwrap();
        assert!(at >= previous, "order broken at {needle}: {transcript}");
        previous = at;
    }
    assert_eq!(
        transcript.matches("fn after_resize()").count(),
        1,
        "the tail line must appear exactly once: {transcript}"
    );
    assert_eq!(
        transcript.matches("Thought for").count(),
        1,
        "one footer: {transcript}"
    );
}

#[test]
pub(super) fn streaming_frames_never_re_render_committed_thinking_text() {
    let mut drawn = Drawn::new((60, 24), Some(0), true);
    drawn.app.thinking_detail = Detail::Expanded;
    let mut thought = (*message(false)).clone();
    thought.row_id = "thought".into();
    thought.kind = RowKind::Thinking;
    thought.streaming = true;
    thought.text = "First paragraph ends here.\n\n".into();
    show(&mut drawn, vec![std::sync::Arc::new(thought.clone())]);
    thought.text = "First paragraph ends here.\n\nSecond paragraph grows".into();
    show(&mut drawn, vec![std::sync::Arc::new(thought.clone())]);
    drawn.app.markdown.rendered.borrow_mut().clear();
    thought.text = "First paragraph ends here.\n\nSecond paragraph grows longer".into();
    show(&mut drawn, vec![std::sync::Arc::new(thought.clone())]);
    thought.text = "First paragraph ends here.\n\nSecond paragraph grows longer still".into();
    show(&mut drawn, vec![std::sync::Arc::new(thought)]);
    let rendered = drawn.app.markdown.rendered.borrow();
    assert!(
        rendered
            .iter()
            .any(|source| source.contains("Second paragraph")),
        "the pending tail still renders while streaming"
    );
    for source in rendered.iter() {
        assert!(
            !source.contains("First paragraph"),
            "committed text re-rendered: {source:?}"
        );
    }
}

#[test]
pub(super) fn streaming_thinking_commits_are_append_only_through_settlement() {
    let blocks: Vec<String> = (1..=30)
        .map(|n| format!("Step{n:02}: check the **lock** and `guard` ordering"))
        .collect();
    let mut drawn = Drawn::new((50, 22), Some(0), true);
    drawn.app.thinking_detail = Detail::Expanded;
    let mut thought = (*message(false)).clone();
    thought.row_id = "thought".into();
    thought.kind = RowKind::Thinking;
    thought.streaming = true;
    let mut scrollbacks: Vec<Vec<String>> = Vec::new();
    for end in 1..=blocks.len() {
        thought.text = blocks[..end].join("\n\n");
        show(&mut drawn, vec![std::sync::Arc::new(thought.clone())]);
        scrollbacks.push(drawn.emu.scrollback.clone());
    }
    for pair in scrollbacks.windows(2) {
        let (earlier, later) = (&pair[0], &pair[1]);
        assert!(
            later.len() >= earlier.len() && later[..earlier.len()] == earlier[..],
            "scrollback rewrote rows mid-stream:\n{earlier:?}\n{later:?}"
        );
    }
    let before = drawn.emu.scrollback.clone();
    assert!(
        before.iter().any(|row| row.contains("Step01:")),
        "closing paragraphs reach scrollback while streaming: {before:?}"
    );
    thought.streaming = false;
    thought.elapsed_ms = Some(1200);
    show(&mut drawn, vec![std::sync::Arc::new(thought)]);
    let after = drawn.emu.scrollback.clone();
    assert!(
        after.len() >= before.len() && after[..before.len()] == before[..],
        "settlement appends, never rewrites:\nbefore: {before:?}\nafter: {after:?}"
    );
    let transcript = drawn.transcript();
    for n in 1..=30 {
        assert_eq!(
            transcript.matches(&format!("Step{n:02}:")).count(),
            1,
            "{transcript}"
        );
    }
    assert_eq!(drawn.emu.flickers, 0);
}

#[test]
pub(super) fn thinking_rows_committed_inside_a_reflow_stay_visible() {
    let mut drawn = Drawn::new((60, 24), Some(0), true);
    drawn.app.thinking_detail = Detail::Expanded;
    let mut thought = (*message(false)).clone();
    thought.row_id = "thought".into();
    thought.kind = RowKind::Thinking;
    thought.streaming = true;
    thought.text = "first paragraph committed during the reflow\n\nsecond starts".into();
    drawn.app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        rows: vec![std::sync::Arc::new(thought.clone())],
        focus: "main".into(),
        history_complete: true,
        ..ViewSnapshot::default()
    })));
    let rows = drawn.app.reflow_history(60);
    let frame = drawn.app.frame(drawn.size);
    let wanted = drawn.screen.wanted_for(drawn.size, frame.live.len());
    drawn.emu = crate::ui::render::testterm::Emu::new(60, 24);
    let mut bytes = drawn.screen.rewrite(drawn.size, &rows, wanted);
    bytes.extend(drawn.screen.render(&frame, drawn.size));
    drawn.emu.feed(&bytes);
    let transcript = drawn.transcript();
    assert_eq!(
        transcript.matches("first paragraph committed").count(),
        1,
        "{transcript}"
    );
    thought.text = "first paragraph committed during the reflow\n\nsecond starts and grows".into();
    show(&mut drawn, vec![std::sync::Arc::new(thought)]);
    let transcript = drawn.transcript();
    assert_eq!(
        transcript.matches("first paragraph committed").count(),
        1,
        "{transcript}"
    );
    assert_eq!(
        transcript.matches("\u{25c6} Thought").count(),
        1,
        "{transcript}"
    );
}

#[test]
pub(super) fn settings_keep_tool_and_thinking_details_independent() {
    use crate::ui::render::panel::strip_escapes;

    for fullscreen in [false, true] {
        for streaming in [false, true] {
            let mut drawn = Drawn::new((100, 40), None, true);
            drawn.app.fullscreen = fullscreen;
            let mut thought = (*message(false)).clone();
            thought.row_id = "thought".into();
            thought.kind = RowKind::Thinking;
            thought.text =
                "Inspect the lock lifetime. The current guard remains held while the asynchronous operation waits for the worker, so the next caller cannot acquire it.\n\nMove the guard outside the await.".into();
            thought.streaming = streaming;
            let mut tool = (*message(false)).clone();
            tool.row_id = "tool".into();
            tool.kind = RowKind::ToolCall;
            tool.text.clear();
            tool.tool_name = Some("exec".into());
            tool.tool_input = Some(serde_json::json!({"command": "cargo check"}));
            tool.result_text = (!streaming).then(|| "Build succeeded".into());
            tool.pending = streaming;
            let mut compacted = (*message(false)).clone();
            compacted.row_id = "compacted".into();
            compacted.kind = RowKind::Compaction;
            compacted.text.clear();
            compacted.compaction = Some(crate::model::view::CompactionView {
                state: CompactionState::Completed,
                text: "The build configuration was checked.".into(),
                detail: None,
                missing_sections: Vec::new(),
                insufficient: Vec::new(),
            });
            let rows = vec![
                message(false),
                compacted.into(),
                thought.into(),
                tool.into(),
            ];
            let snapshot = ViewSnapshot {
                session_id: "s1".into(),
                rows: rows.clone(),
                focus: "main".into(),
                history_complete: true,
                side: Some(SideLine {
                    id: "side".into(),
                    title: None,
                    purpose: "Check the build".into(),
                    state: LineState::Working,
                    rows,
                }),
                ..ViewSnapshot::default()
            };
            drawn
                .app
                .apply(Update::Snapshot(Box::new(snapshot.clone())));
            let frame = drawn.app.frame(drawn.size);
            let defaults =
                strip_escapes(&frame.commits.join("\n")) + &strip_escapes(&frame.live.join("\n"));
            assert!(
                !defaults.contains("Inspect the lock lifetime."),
                "{defaults}"
            );
            assert!(!defaults.contains("cargo check"), "{defaults}");
            drawn.app.open_settings(Setting::ThinkingDetails);
            press(&mut drawn.app, KeyCode::Char(' '));
            press(&mut drawn.app, KeyCode::Esc);
            let theme = test_theme();
            drawn.app = App::new(
                Box::new(Idle),
                MarkdownRenderer::new(&theme),
                theme.palette,
                drawn._home.path().to_path_buf(),
                "/work".into(),
            );
            drawn.app.fullscreen = fullscreen;
            drawn
                .app
                .apply(Update::Snapshot(Box::new(snapshot.clone())));
            let _ = drawn.app.frame(drawn.size);
            let expanded = strip_escapes(&drawn.app.reflow_history(100).join("\n"))
                + &strip_escapes(&drawn.app.frame(drawn.size).live.join("\n"));
            assert_eq!(
                expanded.matches("Inspect the lock lifetime.").count(),
                2,
                "{expanded}"
            );
            assert!(!expanded.contains("cargo check"), "{expanded}");

            drawn.app.open_settings(Setting::ThinkingDetails);
            press(&mut drawn.app, KeyCode::Char(' '));
            press(&mut drawn.app, KeyCode::Esc);
            drawn.app.run_command("tools", "");
            let collapsed = strip_escapes(&drawn.app.reflow_history(100).join("\n"))
                + &strip_escapes(&drawn.app.frame(drawn.size).live.join("\n"));
            assert!(
                !collapsed.contains("Inspect the lock lifetime."),
                "{collapsed}"
            );
            assert!(collapsed.contains("cargo check"), "{collapsed}");

            let theme = test_theme();
            let mut reopened = App::new(
                Box::new(Idle),
                MarkdownRenderer::new(&theme),
                theme.palette,
                drawn._home.path().to_path_buf(),
                "/work".into(),
            );
            reopened.fullscreen = fullscreen;
            reopened.apply(Update::Snapshot(Box::new(snapshot)));
            let frame = reopened.frame(drawn.size);
            let restored =
                strip_escapes(&frame.commits.join("\n")) + &strip_escapes(&frame.live.join("\n"));
            assert!(
                !restored.contains("Inspect the lock lifetime."),
                "{restored}"
            );
            assert!(restored.contains("cargo check"), "{restored}");
            reopened.open_settings(Setting::ToolDetails);
            let frame = reopened.frame(drawn.size);
            let settings = strip_escapes(&frame.live.join("\n"))
                + &strip_escapes(
                    &frame
                        .overlay
                        .map_or_else(Vec::new, |overlay| overlay.rows)
                        .join("\n"),
                );
            assert!(
                settings
                    .lines()
                    .any(|line| line.contains("Tool details") && line.contains("summary")),
                "{settings}"
            );
            assert!(
                settings
                    .lines()
                    .any(|line| line.contains("Thinking details") && line.contains("collapsed")),
                "{settings}"
            );
            press(&mut reopened, KeyCode::Enter);
            press(&mut reopened, KeyCode::Esc);
            let full = strip_escapes(&reopened.reflow_history(100).join("\n"))
                + &strip_escapes(&reopened.frame(drawn.size).live.join("\n"));
            assert_eq!(full.contains("Build succeeded"), !streaming, "{full}");
            reopened.run_command("tools", "");
            let folded = strip_escapes(&reopened.reflow_history(100).join("\n"))
                + &strip_escapes(&reopened.frame(drawn.size).live.join("\n"));
            assert!(!folded.contains("cargo check"), "{folded}");
            assert!(!folded.contains("Inspect the lock lifetime."), "{folded}");
            assert!(
                full.contains("The build configuration was checked."),
                "{full}"
            );
            for text in [&expanded, &collapsed, &folded] {
                assert!(
                    !text.contains("The build configuration was checked."),
                    "{text}"
                );
                assert!(text.contains("Context compacted"), "{text}");
                assert_eq!(text.contains("Context compacted ▸"), fullscreen, "{text}");
            }
            assert_eq!(full.contains("Context compacted ▾"), fullscreen, "{full}");
            for text in [&expanded, &collapsed, &full, &folded] {
                assert_eq!(text.contains(['▸', '▾']), fullscreen, "{text}");
            }
            reopened.set_fullscreen(!fullscreen);
            let frame = reopened.frame((44, 40));
            let switched = strip_escapes(&reopened.reflow_history(44).join("\n"))
                + &strip_escapes(&frame.live.join("\n"));
            assert!(
                !switched.contains("The build configuration was checked."),
                "switching modes restores the collapsed compaction preset: {switched}"
            );
            assert_eq!(
                switched.contains("Context compacted ▸"),
                !fullscreen,
                "{switched}"
            );
            if fullscreen {
                for detail in [Detail::Collapsed, Detail::Summary, Detail::Expanded] {
                    reopened.set_fullscreen(true);
                    let _ = reopened.frame((44, 40));
                    let block = reopened.dropped
                        + reopened
                            .history
                            .iter()
                            .position(|block| matches!(block, Block::Compaction { .. }))
                            .unwrap();
                    assert!(reopened.click(Some(block), 1, 44));
                    let toggled = strip_escapes(&reopened.reflow_history(44).join("\n"));
                    assert_eq!(
                        toggled.contains("The build configuration was checked."),
                        detail != Detail::Expanded,
                        "{toggled}"
                    );
                    reopened.set_fullscreen(false);
                    let _ = reopened.frame((44, 40));
                    let restored = strip_escapes(&reopened.reflow_history(44).join("\n"));
                    assert_eq!(
                        restored.contains("The build configuration was checked."),
                        detail == Detail::Expanded,
                        "{restored}"
                    );
                    assert!(!restored.contains(['▸', '▾']), "{restored}");
                    reopened.run_command("tools", "");
                }
            }
        }
    }
}

#[test]
pub(super) fn a_message_waits_in_the_live_tail_until_the_model_consumes_it() {
    let mut drawn = attached();
    show(&mut drawn, vec![message(true), hook()]);
    let text = drawn.transcript();
    assert!(text.contains("find the leak"), "a pending message is drawn");
    assert!(
        text.find("find the leak") < text.find("Hook context · 1 line"),
        "its hook's context follows it in the tail: {text}"
    );
    assert!(
        !drawn
            .app
            .history
            .iter()
            .any(|block| matches!(block, Block::User { .. } | Block::Hook { .. })),
        "neither the message nor its hook context is committed while unread"
    );
    show(&mut drawn, vec![message(false), hook()]);
    let user = drawn
        .app
        .history
        .iter()
        .position(|block| matches!(block, Block::User { text, .. } if text == "find the leak"))
        .expect("a consumed message settles into scrollback");
    let hook = drawn
        .app
        .history
        .iter()
        .position(|block| matches!(block, Block::Hook { .. }))
        .expect("its hook context commits with it");
    assert!(
        user < hook,
        "the message commits first and its hook row right after it"
    );
}

#[test]
pub(super) fn scrollback_settles_a_message_and_its_hook_context_together() {
    let mut drawn = attached();
    show(&mut drawn, vec![message(true), hook(), stopped()]);
    let user = drawn
        .app
        .history
        .iter()
        .position(|block| matches!(block, Block::User { .. }))
        .expect("the message is committed");
    let hook = drawn
        .app
        .history
        .iter()
        .position(|block| matches!(block, Block::Hook { .. }))
        .expect("its hook context is committed with it");
    let stop = drawn
        .app
        .history
        .iter()
        .position(|block| matches!(block, Block::Status { text, .. } if text == "stopped"))
        .expect("the stop is committed");
    assert!(
        user < hook && hook < stop,
        "a later settled row commits the message, then its hook row, then itself"
    );
    let text = drawn.transcript();
    assert!(
        text.find("find the leak") < text.find("Hook context · 1 line"),
        "{text}"
    );
}

#[test]
pub(super) fn scrollback_settles_a_pending_message_before_rows_that_came_after_it() {
    let mut drawn = attached();
    show(&mut drawn, vec![message(true), stopped()]);
    let text = drawn.transcript();
    assert!(
        text.find("find the leak") < text.find("stopped"),
        "the message stays where it was said, above the stop: {text}"
    );
    let user = drawn
        .app
        .history
        .iter()
        .position(|block| matches!(block, Block::User { .. }))
        .expect("the message is committed");
    let stop = drawn
        .app
        .history
        .iter()
        .position(|block| matches!(block, Block::Status { text, .. } if text == "stopped"))
        .expect("the stop is committed");
    assert!(user < stop, "the message is committed before the stop");
    assert!(
        matches!(drawn.app.history[user], Block::User { pending: false, .. }),
        "a committed row cannot keep the pending hint"
    );
    show(&mut drawn, vec![message(false), stopped()]);
    assert_eq!(
        drawn
            .app
            .history
            .iter()
            .filter(|block| matches!(block, Block::User { .. }))
            .count(),
        1,
        "consuming the message does not commit a second copy"
    );
}

#[test]
pub(super) fn fullscreen_settles_a_committed_message_in_place() {
    let mut drawn = attached();
    drawn.app.fullscreen = true;
    let size = (80, 40);
    let mut full = FullScreen::new(size, false);
    let paint = |drawn: &mut Drawn, full: &mut FullScreen| {
        let frame = drawn.app.frame(size);
        full.render(&frame, size, &drawn.app.palette, &drawn.app)
    };
    let displayed = |pending| {
        let mut row = message(pending);
        std::sync::Arc::make_mut(&mut row).display = Some("find the leak [Image #1]".into());
        row
    };
    show(&mut drawn, vec![displayed(true)]);
    assert!(
        drawn.app.history.iter().any(|block| matches!(
            block,
            Block::User { text, display, pending: true, .. } if text == "find the leak" && display.as_deref() == Some("find the leak [Image #1]")
        )),
        "fullscreen commits the message where it was said"
    );
    assert!(
        !paint(&mut drawn, &mut full).is_empty(),
        "the pending row is painted"
    );
    show(&mut drawn, vec![displayed(false)]);
    assert!(
        drawn.app.history.iter().any(|block| matches!(
            block,
            Block::User { text, display, pending: false, .. } if text == "find the leak" && display.as_deref() == Some("find the leak [Image #1]")
        )),
        "fullscreen rewrites the same row once the model reads it"
    );
    assert!(
        !paint(&mut drawn, &mut full).is_empty(),
        "the settled row is painted again"
    );
    assert!(
        !drawn
            .app
            .history
            .iter()
            .any(|block| matches!(block, Block::User { pending: true, .. })),
        "no pending copy is left behind"
    );
}

#[test]
pub(super) fn leaving_fullscreen_prints_a_pending_message_settled() {
    let mut drawn = attached();
    drawn.app.fullscreen = true;
    show(&mut drawn, vec![message(true)]);
    assert!(
        drawn.app.history.iter().any(|block| matches!(
            block,
            Block::User { text, pending: true, .. } if text == "find the leak"
        )),
        "fullscreen commits the pending row"
    );
    drawn.app.set_fullscreen(false);
    drawn.draw();
    assert!(
        drawn.app.history.iter().any(|block| matches!(
            block,
            Block::User { text, pending: false, .. } if text == "find the leak"
        )),
        "scrollback prints the row it cannot recolour"
    );
    assert_eq!(
        drawn
            .app
            .history
            .iter()
            .filter(|block| matches!(block, Block::User { .. }))
            .count(),
        1,
        "the hint is dropped, not printed a second time"
    );
}

#[test]
pub(super) fn timeline_dialogs_keep_actions_drafts_and_history_in_both_modes() {
    use crate::ui::render::panel::visible_width;

    for locale in [i18n::Locale::En, i18n::Locale::ZhCn] {
        i18n::set(locale);
        for fullscreen in [false, true] {
            for size in [(32, 12), (48, 24), (80, 24), (120, 40)] {
                let mut drawn = Drawn::new(size, None, true);
                drawn.app.fullscreen = fullscreen;
                resume_asks(&mut drawn, 12);
                drawn.app.snapshot.as_mut().unwrap().ended =
                    Some((45, crate::model::view::TurnEnd::Completed));
                let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
                drawn.app.host = Box::new(Recorder(sent.clone()));
                drawn.app.composer.set_draft("unfinished draft");
                let mut full = FullScreen::new(size, true);
                let mut screen = Screen::new(size, true);
                let mut emu =
                    crate::ui::render::testterm::Emu::new(size.0 as usize, size.1 as usize);
                if fullscreen {
                    let frame = drawn.app.frame(size);
                    let bytes = full.render(&frame, size, &drawn.app.palette, &drawn.app);
                    emu.feed(&bytes);
                    full.scroll_to_top();
                }
                let mut shown = |app: &mut App| {
                    let frame = app.frame(size);
                    let rows = frame.overlay.as_ref().map_or(&frame.live, |o| &o.rows);
                    assert!(rows.iter().all(|row| visible_width(row) <= size.0 as usize));
                    if size.0 == 32 && matches!(app.prompt, Some(Prompt::Fork(_))) {
                        let lines: Vec<_> = rows
                            .iter()
                            .map(|row| crate::ui::render::panel::strip_escapes(row))
                            .collect();
                        for line in lines
                            .iter()
                            .skip_while(|line| !line.trim().starts_with('╭'))
                            .skip(1)
                            .take_while(|line| !line.trim().starts_with('╰'))
                        {
                            let text = line.trim().trim_matches('│').trim();
                            assert!(
                                !text.is_empty() && text != "…",
                                "compact fork dialog has no empty or ellipsis-only rows: {lines:?}"
                            );
                        }
                    }
                    let bytes = if fullscreen {
                        full.render(&frame, size, &app.palette, app)
                    } else {
                        screen.render(&frame, size)
                    };
                    emu.feed(&bytes);
                    emu.rows_text()
                        .join("\n")
                        .replace(['\0', '│'], "")
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                };
                let before = shown(&mut drawn.app);
                drawn.app.run_command("fork", "");
                let text = shown(&mut drawn.app);
                for label in [t("Fork session"), t("1. Create fork"), t("2. Cancel")] {
                    assert!(
                        text.contains(label),
                        "{size:?} fullscreen={fullscreen}: {text}"
                    );
                }
                drawn.key(KeyCode::Char('x'));
                assert!(shown(&mut drawn.app).contains(t("2. Cancel")));
                drawn.key(KeyCode::Enter);
                assert!(sent.borrow().is_empty(), "Enter defaults to cancel");
                let after = shown(&mut drawn.app);
                assert!(after.contains("unfinished draft"));
                if fullscreen {
                    assert_eq!(after, before, "cancelling restores the scrolled transcript");
                }
                drawn.app.run_command("timeline", "");
                drawn.key(KeyCode::Home);
                drawn.key(KeyCode::Down);
                drawn.key(KeyCode::Enter);
                let text = shown(&mut drawn.app);
                assert!(text.contains(t("Timeline actions")), "{text}");
                assert!(text.contains(t("Jump to message")), "{text}");
                drawn.key(KeyCode::End);
                let text = shown(&mut drawn.app);
                assert!(text.contains(t("Fork session")), "{text}");
                assert!(text.contains(t("Before this message")), "{text}");
                assert!(text.contains("#2"), "the selected message is named: {text}");
                drawn.key(KeyCode::Enter);
                assert!(shown(&mut drawn.app).contains("ask 1"));
                drawn.key(KeyCode::Esc);
                let text = shown(&mut drawn.app);
                assert!(text.contains(t("Timeline actions")), "{text}");
                assert!(text.contains(t("Fork session")), "{text}");
                drawn.key(KeyCode::Esc);
                drawn.key(KeyCode::Enter);
                drawn.key(KeyCode::Char('2'));
                assert_eq!(drawn.app.composer.text(), "ask 1");
                let text = shown(&mut drawn.app);
                assert!(!text.contains(t("Timeline actions")), "{text}");
                drawn.app.run_command("timeline", "");
                drawn.key(KeyCode::Home);
                drawn.key(KeyCode::Down);
                drawn.key(KeyCode::Enter);
                drawn.key(KeyCode::Char('5'));
                shown(&mut drawn.app);
                drawn.key(KeyCode::Up);
                drawn.key(KeyCode::Enter);
                shown(&mut drawn.app);
                assert!(matches!(
                    sent.borrow().as_slice(),
                    [Command::Fork { at: 1, .. }]
                ));
                assert!(
                    emu.scrollback
                        .iter()
                        .all(|row| !row.contains(t("1. Create fork"))
                            && !row.contains(t("Timeline actions"))),
                    "dialogs must not become terminal history"
                );
            }
        }
    }
    i18n::set(i18n::Locale::En);
}

#[test]
pub(super) fn a_timeline_jump_in_scrollback_draws_earlier_history_from_the_message() {
    let mut drawn = Drawn::new((80, 40), None, true);
    resume_asks(&mut drawn, 120);
    let text = drawn.transcript();
    assert!(
        !text.contains("ask 19\n") && text.contains("ask 20"),
        "{text}"
    );
    assert!(
        text.find("/earlier").unwrap() < text.find("ask 20").unwrap(),
        "{text}"
    );
    drawn.app.run_command("timeline", "");
    assert!(matches!(drawn.app.prompt, Some(Prompt::Timeline(_))));
    drawn.key(KeyCode::Home);
    drawn.key(KeyCode::Down);
    drawn.key(KeyCode::Down);
    drawn.key(KeyCode::Enter);
    drawn.key(KeyCode::Enter);
    assert!(drawn.app.prompt.is_none(), "a jump closes the panel");
    let text = drawn.transcript();
    let page = text.find("Earlier history").expect("the page is drawn");
    assert!(text[page..].contains("ask 2"), "{text}");
    assert!(!text[page..].contains("ask 1\n"), "{text}");
    drawn.app.run_command("timeline", "");
    drawn.key(KeyCode::Enter);
    drawn.key(KeyCode::Enter);
    assert_eq!(
        drawn.app.notice.as_ref().map(|(text, _)| text.as_str()),
        Some(t("Already on screen above; /tui jumps to it"))
    );

    let mut full = Drawn::new((80, 40), None, true);
    full.app.fullscreen = true;
    resume_asks(&mut full, 120);
    full.app.run_command("timeline", "");
    full.key(KeyCode::Home);
    full.key(KeyCode::Down);
    full.key(KeyCode::Enter);
    full.key(KeyCode::Enter);
    let picked = full
        .app
        .history
        .iter()
        .position(|block| matches!(block, Block::User { text, .. } if text == "ask 1"))
        .expect("the message is drawn");
    assert_eq!(
        full.app.jump,
        Some(Jump::Block(full.app.dropped + picked)),
        "fullscreen picks the drawn message rather than scrolling to it"
    );
}

#[test]
pub(super) fn fullscreen_tops_earlier_history_with_a_load_more_row() {
    let mut drawn = Drawn::new((80, 40), None, true);
    drawn.app.fullscreen = true;
    resume_asks(&mut drawn, 230);
    let first = |app: &App| {
        app.history
            .iter()
            .position(|block| matches!(block, Block::LoadMore(_)))
    };
    let at = first(&drawn.app).expect("the load-more row");
    assert!(matches!(drawn.app.history[at], Block::LoadMore(130)));
    assert!(matches!(&drawn.app.history[at + 1], Block::User { text, .. } if text == "ask 130"));
    assert_eq!(drawn.app.cards(at), [LOAD_MORE]);
    drawn.app.open_card(LOAD_MORE);
    drawn.draw();
    let at = first(&drawn.app).expect("still earlier history");
    assert!(matches!(drawn.app.history[at], Block::LoadMore(30)));
    let kept = drawn
        .app
        .history
        .iter()
        .position(|block| matches!(block, Block::User { text, .. } if text == "ask 130"))
        .expect("the old top is drawn again");
    assert_eq!(drawn.app.jump, Some(Jump::Before(drawn.app.dropped + kept)));
    drawn.app.jump = None;
    drawn.app.open_card(LOAD_MORE);
    drawn.draw();
    assert_eq!(first(&drawn.app), None, "everything is drawn");
    assert!(
        drawn
            .app
            .history
            .iter()
            .any(|block| matches!(block, Block::User { text, .. } if text == "ask 0"))
    );
}

#[test]
fn fullscreen_copies_the_clicked_message_with_its_attachment_markers() {
    use crate::ui::render::fullscreen::MouseOutcome;
    use crate::ui::terminal::{MouseEvent, MouseKind};

    let mut projection = crate::projection::Projection::default();
    let image = serde_json::json!({"type": "image", "source": {"type": "url", "mediaType": "image/png", "url": "https://invalid.example/private.png"}});
    let file = serde_json::json!({"type": "attachment", "text": "[notes.txt](/files/notes.txt)", "fileId": "private-id", "name": "notes.txt", "bytes": 12});
    let text = "  Inspect this long line without copying the terminal wrap.\n\
        [typed](/tmp/db.session-files/ea2630c7-a0b7-4ad7-8cea-d0b930f8236e/notes.txt)  ";
    let messages = [
        vec![
            image.clone(),
            serde_json::json!({"type":"text", "text":text}),
            file.clone(),
        ],
        vec![image],
        vec![file],
    ];
    for (index, content) in messages.iter().enumerate() {
        for (offset, name) in ["message", "applied", "consumed"].into_iter().enumerate() {
            let data = if name == "message" {
                serde_json::json!({"user": {"content": content}, "mode": "queue"})
            } else {
                serde_json::json!({"input_id": format!("message-{index}")})
            };
            let event = serde_json::from_value(serde_json::json!({
                "id": format!("{name}-{index}"), "sequence": 3 * index + offset + 1, "create_at": 1,
                "type": "input", "name": name, "data": data,
            }))
            .unwrap();
            projection.apply("main", &event);
        }
    }
    let mut drawn = attached();
    drawn.app.set_fullscreen(true);
    show(&mut drawn, projection.snapshot().rows);
    let size = (44, 40);
    let mut full = FullScreen::new(size, false);
    let mut emu = crate::ui::render::testterm::Emu::new(44, 40);
    let frame = drawn.app.frame(size);
    emu.feed(&full.render(&frame, size, &drawn.app.palette, &drawn.app));
    let mut copied = Vec::new();
    for (row, line) in emu.rows_text().iter().enumerate() {
        if let Some(column) = line.find("[Copy]") {
            let mouse = |kind| MouseEvent {
                kind,
                column: column as u16,
                row: row as u16,
            };
            full.mouse(mouse(MouseKind::Press), &drawn.app);
            let MouseOutcome::CopyMessage {
                block,
                text,
                media: false,
            } = full.mouse(mouse(MouseKind::Release), &drawn.app)
            else {
                panic!("expected the clicked message");
            };
            let index = copied.len();
            assert_eq!(drawn.app.cut(block), Some((index * 3) as u64));
            if cfg!(target_os = "macos") && !crate::media::clipboard::terminal::native_unreachable()
            {
                let column = line.find("[Copy with attachments]").unwrap() as u16;
                full.mouse(
                    MouseEvent {
                        column,
                        ..mouse(MouseKind::Press)
                    },
                    &drawn.app,
                );
                assert_eq!(
                    full.mouse(
                        MouseEvent {
                            column,
                            ..mouse(MouseKind::Release)
                        },
                        &drawn.app
                    ),
                    MouseOutcome::CopyMessage {
                        block,
                        text: text.clone(),
                        media: true
                    }
                );
            }
            let mut message = CopiedMessage::new(text.clone(), false);
            let original: Vec<dim_agent_types::ContentBlock> =
                serde_json::from_value(serde_json::json!(messages[index])).unwrap();
            message.input = Some(dim_agent_types::UserInput {
                content: original.clone(),
            });
            assert!(!message.prepare_text());
            let paste = message.text.replace('\n', "\r");
            assert_eq!(
                message.text,
                text.replace("[notes.txt](/files/notes.txt)", "[notes.txt]")
            );
            drawn.app.copied = Some(message);
            drawn.app.handle(InputEvent::Paste(paste));
            let ComposerOutcome::SubmitDraft { parts, .. } = drawn.app.composer.submit() else {
                panic!("paste must restore real attachment blocks");
            };
            let expected: Vec<_> = original
                .into_iter()
                .map(|block| match block {
                    dim_agent_types::ContentBlock::Text { text } => DraftPart::Text(text),
                    block => DraftPart::Block(block),
                })
                .collect();
            assert_eq!(parts, expected);
            copied.push(text);
        }
    }
    assert_eq!(
        copied,
        [
            format!("[Image #1]\n{text}\n[notes.txt](/files/notes.txt)"),
            "[Image #1]".into(),
            "[notes.txt](/files/notes.txt)".into(),
        ]
    );
    drawn
        .app
        .handle(InputEvent::Paste("from another app".into()));
    drawn.app.handle(InputEvent::Paste(copied[2].clone()));
    assert!(matches!(
        drawn.app.composer.submit(),
        ComposerOutcome::Submit(_)
    ));
}

#[test]
pub(super) fn image_markers_stay_out_of_reused_message_drafts() {
    let mut projection = crate::projection::Projection::default();
    let input: crate::wire::Event = serde_json::from_value(serde_json::json!({
        "id": "image", "sequence": 1, "create_at": 1, "type": "input", "name": "message",
        "data": {"user": {"content": [
            {"type": "text", "text": "look [Image #7]"},
            {"type": "image", "source": {"type": "url", "mediaType": "image/png", "url": "https://invalid.example/image.png"}},
        ]}, "mode": "queue"},
    })).unwrap();
    projection.apply("main", &input);
    for (sequence, name) in [(2, "applied"), (3, "consumed")] {
        let control = serde_json::from_value(serde_json::json!({
            "id": format!("image-{name}"), "sequence": sequence, "create_at": sequence,
            "type": "input", "name": name, "data": {"input_id": "image"},
        }))
        .unwrap();
        projection.apply("main", &control);
    }
    let mut snapshot = projection.snapshot();
    snapshot.session_id = "s1".into();
    snapshot.focus = "main".into();
    snapshot.history_complete = true;
    let mut drawn = Drawn::new((80, 40), None, true);
    let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    drawn.app.host = Box::new(Recorder(sent.clone()));
    drawn.app.apply(Update::Snapshot(Box::new(snapshot)));
    drawn.draw();
    assert!(drawn.transcript().contains("[Image #1]"));
    let row_id = drawn.app.snapshot.as_ref().unwrap().rows[0].row_id.clone();
    let message = drawn
        .app
        .history
        .iter()
        .position(|block| matches!(block, Block::User { .. }))
        .unwrap();
    assert_eq!(
        Document::message(&drawn.app, message),
        Some("look [Image #7]")
    );
    for action in [
        TimelineAction::Edit,
        TimelineAction::Quote,
        TimelineAction::Branch,
        TimelineAction::Fork,
    ] {
        drawn.app.composer.clear();
        drawn.app.line_draft = None;
        drawn.app.timeline(&row_id, action);
        if action == TimelineAction::Fork {
            drawn.key(KeyCode::Char('y'));
            drawn.app.apply(Update::Switched {
                session_id: "forked".into(),
                kind: SwitchKind::Forked,
                cwd: None,
            });
        }
        assert!(drawn.app.composer.text().contains("look [Image #7]"));
        assert!(!drawn.app.composer.text().contains("[Image #1]"));
        drawn.key(KeyCode::Enter);
        match sent.borrow().last().unwrap() {
            Command::Submit { text, .. } => assert!(!text.contains("[Image #1]")),
            Command::OpenLine { prompt, .. } => assert_eq!(prompt, "look [Image #7]"),
            _ => panic!("message reuse must submit text or open a line"),
        }
    }
    projection.set_running(true);
    let mut queued = input;
    queued.id = "queued-image".into();
    queued.sequence = 2;
    projection.apply("main", &queued);
    let mut snapshot = projection.snapshot();
    snapshot.session_id = "s1".into();
    snapshot.focus = "main".into();
    drawn.app.apply(Update::Snapshot(Box::new(snapshot)));
    drawn.app.composer.clear();
    let before = sent.borrow().len();
    let _ = drawn
        .app
        .handle(InputEvent::Key(crate::ui::terminal::KeyEvent::new(
            KeyCode::Left,
            Modifiers::SHIFT,
        )));
    assert!(drawn.app.composer.is_empty());
    assert_eq!(sent.borrow().len(), before);
    assert!(drawn.app.notices.last().unwrap().contains("stay queued"));
    assert_eq!(
        drawn.app.snapshot.as_ref().unwrap().queued[0].id,
        "queued-image"
    );
}

#[test]
pub(super) fn timeline_letters_edit_quote_and_branch_the_message() {
    let mut drawn = Drawn::new((80, 40), None, true);
    resume_asks(&mut drawn, 3);
    drawn.app.run_command("timeline", "");
    drawn.key(KeyCode::Up);
    drawn.key(KeyCode::Char('e'));
    assert!(drawn.app.prompt.is_none());
    assert_eq!(drawn.app.composer.text(), "ask 1");
    drawn.app.composer.clear();
    drawn.app.run_command("timeline", "");
    drawn.key(KeyCode::Char('b'));
    let draft = drawn.app.line_draft.as_ref().expect("a line draft");
    assert_eq!((draft.parent.as_str(), draft.at), ("main", 2));
    assert_eq!(drawn.app.composer.text(), "ask 2");
}

#[test]
pub(super) fn editing_a_message_that_loaded_a_skill_prefills_the_operators_text_only() {
    let mut drawn = Drawn::new((80, 40), None, true);
    let mut projection = crate::projection::Projection::default();
    let event: crate::wire::Event = serde_json::from_value(serde_json::json!({
        "id": "input-1", "sequence": 1, "create_at": 1,
        "type": "input", "name": "message",
        "data": {"user": {"content": [
            {"type": "text", "text": "check the build"},
            {"type": "text", "text": "<dim-skill name=\"checkin\">\nSkill: checkin\nDescription: D\nFile: /x/SKILL.md\n\nInstructions:\nBODY\n</dim-skill>"},
        ]}, "mode": "queue"},
    }))
    .unwrap();
    projection.apply("main", &event);
    let applied: crate::wire::Event = serde_json::from_value(serde_json::json!({
        "id": "applied-1", "sequence": 2, "create_at": 2,
        "type": "input", "name": "applied", "data": {"input_id": "input-1"},
    }))
    .unwrap();
    projection.apply("main", &applied);
    let mut snapshot = projection.snapshot();
    snapshot.session_id = "s1".into();
    snapshot.focus = "main".into();
    snapshot.history_complete = true;
    drawn.app.apply(Update::Snapshot(Box::new(snapshot)));
    drawn.draw();
    drawn.app.run_command("timeline", "");
    drawn.key(KeyCode::Up);
    drawn.key(KeyCode::Char('e'));
    assert_eq!(drawn.app.composer.text(), "check the build");
}

#[test]
pub(super) fn fullscreen_home_adapts_to_the_viewport_and_yields_to_the_session() {
    let mut drawn = Drawn::new((92, 22), None, true);
    assert!(drawn.app.frame(drawn.size).home.is_empty());
    drawn.app.set_fullscreen(true);
    drawn.app.set_notice("fixture notice");
    let home = drawn.app.frame(drawn.size).home;
    let palette = &drawn.app.palette;
    for (row, mark) in home.iter().skip(1).zip(STARTUP_LOGO) {
        assert!(row.contains(&fg(mark, &palette.accent)), "{row:?}");
    }
    assert!(home[3].contains(&fg("Ctrl+P", &palette.keybind)));
    let render_frame = |app: &mut App, size: (u16, u16)| {
        let frame = app.frame(size);
        let mut screen = FullScreen::new(size, true);
        let mut emu = crate::ui::render::testterm::Emu::new(size.0.into(), size.1.into());
        emu.feed(&screen.render(&frame, size, &app.palette, app));
        emu.rows_text()
    };
    let wide = render_frame(&mut drawn.app, drawn.size).join("\n");
    assert!(
        wide.contains("Welcome to DIM") && wide.contains("Ctrl+P"),
        "{wide}"
    );
    assert!(wide.contains("fixture notice"), "{wide}");
    let narrow = render_frame(&mut drawn.app, (32, 22)).join("\n");
    assert!(
        narrow.contains("DIM") && narrow.contains("/resume"),
        "{narrow}"
    );
    assert!(!narrow.contains(STARTUP_LOGO[0]), "{narrow}");
    let short = render_frame(&mut drawn.app, (92, 9));
    assert!(short.iter().any(|row| row.trim() == "DIM"), "{short:?}");
    assert!(
        short.iter().all(|row| !row.contains("/resume")),
        "{short:?}"
    );

    drawn.app.apply(Update::Switched {
        session_id: "s1".into(),
        kind: SwitchKind::Resumed,
        cwd: None,
    });
    drawn.show(&[("m1", "session transcript")], "main", true);
    assert!(drawn.app.frame(drawn.size).home.is_empty());
    let attached = render_frame(&mut drawn.app, drawn.size).join("\n");
    assert!(attached.contains("session transcript"), "{attached}");
    assert!(!attached.contains("/resume"), "{attached}");
}

#[test]
pub(super) fn entering_fullscreen_reloads_the_shown_transcript() {
    let mut drawn = Drawn::new((80, 40), None, true);
    drawn.show(&[("m1", "first session work")], "main", true);
    drawn.app.apply(Update::Switched {
        session_id: "s2".into(),
        kind: crate::model::session::SwitchKind::Resumed,
        cwd: None,
    });
    drawn.show(&[("m2", "second session work")], "main", true);
    let committed = |app: &App| format!("{:?}", app.history);
    assert!(committed(&drawn.app).contains("first session work"));

    drawn.app.fullscreen = true;
    drawn.app.redraw_window();
    let _ = drawn.app.frame(drawn.size);
    let shown = committed(&drawn.app);
    assert!(shown.contains("second session work"), "{shown}");
    assert!(!shown.contains("first session work"), "{shown}");
}

#[test]
pub(super) fn a_session_switch_drops_a_line_boundary_the_old_one_still_owed() {
    let mut drawn = Drawn::new((80, 40), None, true);
    drawn.show(&[("m1", "main work")], "main", true);
    drawn.show(&[("l1", "line work")], "b-7c", true);
    let snapshot = |session: &str, focus: &str, complete: bool| {
        Update::Snapshot(Box::new(ViewSnapshot {
            session_id: session.into(),
            focus: focus.into(),
            history_complete: complete,
            ..ViewSnapshot::default()
        }))
    };
    drawn.app.apply(snapshot("s1", "main", false));
    drawn.draw();
    assert!(
        !drawn.transcript().contains("⑂ main"),
        "the boundary of the line shown first is still owed"
    );
    drawn.app.apply(Update::Switched {
        session_id: "s2".into(),
        kind: crate::model::session::SwitchKind::Resumed,
        cwd: None,
    });
    drawn.app.apply(snapshot("s2", "main", true));
    drawn.draw();
    let text = drawn.transcript();
    assert!(text.contains("resumed s2"), "{text}");
    assert!(
        !text.contains("⑂ main"),
        "the new session starts at main: {text}"
    );
    assert_eq!(text.matches("⑂ b-7c").count(), 1, "{text}");
}

pub(super) fn questions() -> crate::model::question::Call {
    use crate::model::question::{Call, Choice, Question};
    let choices = |n: usize| {
        (0..n)
            .map(|i| Choice {
                label: format!("option {i}"),
                description: (i % 2 == 0).then(|| format!("about option {i}")),
            })
            .collect()
    };
    let question = |id: &str, n: usize| Question {
        id: id.into(),
        header: Some(id.into()),
        question: format!("Which {id}?"),
        options: choices(n),
        multi_select: false,
        allow_custom: true,
    };
    Call {
        branch_id: "main".into(),
        request_id: "ask".into(),
        call_id: "call".into(),
        questions: vec![question("tall", 6), question("short", 2)],
    }
}

#[test]
pub(super) fn menus_and_questions_never_lift_the_composer_twice() {
    for (size, origin, synchronized) in [
        ((80, 40), None, true),
        ((80, 40), None, false),
        ((80, 40), Some(0), true),
        ((80, 40), Some(3), false),
        ((32, 8), None, true),
        ((32, 8), None, false),
        ((40, 10), None, true),
        ((40, 10), None, false),
    ] {
        let mut drawn = Drawn::new(size, origin, synchronized);
        let start = drawn.anchor();
        let round = |drawn: &mut Drawn| {
            let scrolled = drawn.scrolled();
            let mut last = drawn.anchor();
            let mut check = |drawn: &Drawn, what: &str| {
                let at = drawn.anchor();
                let bottom = !drawn.emu.row(drawn.size.1 as usize - 1).is_empty();
                assert!(
                    at >= last || bottom,
                    "{what}: the composer moved up from {last} to {at}: {:#?}",
                    drawn.emu.rows_text()
                );
                last = at;
            };
            drawn.key(KeyCode::Char('/'));
            check(drawn, "menu opened");
            drawn.key(KeyCode::Down);
            drawn.key(KeyCode::Esc);
            drawn.key(KeyCode::Esc);
            check(drawn, "menu closed");
            drawn.ask(questions());
            check(drawn, "question asked");
            drawn.key(KeyCode::Tab);
            check(drawn, "short question");
            drawn.key(KeyCode::Tab);
            check(drawn, "review");
            drawn.key(KeyCode::BackTab);
            drawn.key(KeyCode::BackTab);
            check(drawn, "tall question again");
            drawn.answered();
            check(drawn, "answered");
            (
                drawn.scrolled() - scrolled,
                drawn.anchor(),
                drawn.emu.rows_text(),
            )
        };
        let first = round(&mut drawn);
        let label = format!("size {size:?} origin {origin:?} sync {synchronized}");
        if origin.is_some() {
            assert_eq!(first.0, 0, "{label}: room below, nothing scrolls");
            assert_eq!(
                first.1, start,
                "{label}: the composer stayed: {:#?}",
                first.2
            );
        }
        for _ in 0..4 {
            let again = round(&mut drawn);
            assert_eq!(again.0, 0, "{label}: scrolled again: {:#?}", again.2);
            assert_eq!(again.1, first.1, "{label}");
            assert_eq!(again.2, first.2, "{label}");
        }
        assert_eq!(drawn.emu.flickers, 0, "{label}");
    }
}

#[test]
pub(super) fn the_queue_strip_holds_its_height_as_the_queue_drains() {
    let p = &test_theme().palette;
    let item = |n: usize| (format!("id{n}"), format!("message {n}"));
    let three: Vec<_> = (1..=3).map(item).collect();
    let hint = tf(QUEUE_HINT, &[("key", "Ctrl+S")]);
    let full = queue_strip(&three, 3, 80, p, &hint);
    assert_eq!(queue_strip(&three[..1], 3, 80, p, &hint).len(), full.len());
}

#[test]
pub(super) fn the_queue_strip_names_only_commands_that_exist() {
    let previous = i18n::active();
    for (locale, code, _) in i18n::LOCALES {
        i18n::set(locale);
        for hint in [QUEUE_HINT, QUEUE_HINT_MORE] {
            let text = t(hint);
            for (at, _) in text.match_indices('/') {
                let name: String = text[at + 1..]
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                    .collect();
                if name.is_empty() {
                    continue;
                }
                assert!(
                    COMMANDS.iter().any(|command| command.slash
                        && (command.name == name || command.aliases.contains(&name.as_str()))),
                    "{code}: {text:?} names /{name}, which is not a command"
                );
            }
        }
    }
    i18n::set(previous);
}

#[test]
pub(super) fn a_settled_shell_run_keeps_its_status_row() {
    let theme = test_theme();
    let p = &theme.palette;
    let markdown = MarkdownRenderer::new(&theme);
    let output = vec!["one".to_owned(), "two".to_owned()];
    let live = render_shell("ls", false, &output, 0, Some(("Running…", &p.muted)), 60, p);
    let settled = render_block(
        &Block::Shell(ShellRun {
            command: "ls".to_owned(),
            outcome: ShellOutcome::Exited(0),
            output,
            total_lines: 2,
            private: false,
        }),
        60,
        p,
        &markdown,
        false,
    );
    assert_eq!(settled.len(), live.len());
}

#[test]
pub(super) fn startup_panels_keep_their_greeting_and_width_in_narrow_terminals() {
    let theme = test_theme();
    let opened = WebOpened {
        url: "http://127.0.0.1:43201/",
        sign_in: None,
        session_id: None,
    };
    for cols in [120, 31, 30, 29, 24, 15] {
        let welcome = banner(
            cols,
            &theme.palette,
            "/work",
            "main",
            &dim_agent_capabilities::build::current(),
        );
        let web = web_panel(cols, &theme.palette, &opened);
        for panel in [&welcome, &web] {
            for row in panel.lines() {
                assert_eq!(width_of(row), cols - 2, "{cols}: {row:?}");
            }
        }
        if cols >= 29 {
            assert!(
                welcome.contains(&dim_agent_capabilities::build::current()),
                "{welcome}"
            );
            assert!(web.contains(t("DIM Web is ready")), "{web}");
        }
    }
}

#[test]
pub(super) fn committed_chunks_start_with_a_blank_row_and_are_padded() {
    let text = chunk(&["◆ hello".to_owned(), "  world".to_owned()]);
    assert_eq!(text, "\n ◆ hello\n   world\n");
    assert_eq!(crate::ui::text::display_width("◆ hello"), 7);
}

pub(super) fn asked() -> (
    App,
    std::rc::Rc<std::cell::RefCell<Vec<Command>>>,
    tempfile::TempDir,
) {
    asked_over(ViewSnapshot::default())
}

pub(super) fn asked_over(
    mut snapshot: ViewSnapshot,
) -> (
    App,
    std::rc::Rc<std::cell::RefCell<Vec<Command>>>,
    tempfile::TempDir,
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
    let mut call = questions();
    call.questions.truncate(1);
    snapshot.session_id = "s1".into();
    snapshot.projection_id = 7;
    snapshot.focus = "main".into();
    snapshot.questions = vec![call];
    app.apply(Update::Snapshot(Box::new(snapshot)));
    (app, sent, home)
}

pub(super) fn press(app: &mut App, code: KeyCode) {
    let _ = app.handle(InputEvent::Key(crate::ui::terminal::KeyEvent::new(
        code,
        Modifiers::NONE,
    )));
}

pub(super) fn typed(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

pub(super) fn selection(app: &App) -> Option<Vec<String>> {
    match &app.prompt {
        Some(Prompt::Ask(prompt)) => prompt.selections.get("tall").cloned(),
        _ => None,
    }
}

#[test]
pub(super) fn effort_picker_preserves_pending_questions_and_rejects_stale_model_choices() {
    for fullscreen in [false, true] {
        let (mut app, sent, _home) = asked();
        app.fullscreen = fullscreen;
        app.apply(Update::Ready(Configuration {
            catalog_provider_id: None,
            provider_id: "relay".into(),
            model_id: "reasoner".into(),
            model_preferences: None,
            auto_compact_window: None,
            auto_compact_window_explicit: false,
            capability_snapshot: None,
        }));
        press(&mut app, KeyCode::Char(' '));
        let answer = selection(&app);
        for (result, message) in [
            (
                Err("Reasoning not supported".into()),
                "Reasoning not supported",
            ),
            (
                Ok(crate::client::configure::EffortChoices {
                    model: "relay / reasoner".into(),
                    current: None,
                    choices: Vec::new(),
                }),
                "does not advertise",
            ),
        ] {
            let before = sent.borrow().len();
            typed(&mut app, "/effort");
            press(&mut app, KeyCode::Enter);
            assert!(
                app.frame((36, 16))
                    .live
                    .join("\n")
                    .contains(t("Loading reasoning efforts…"))
            );
            app.apply(Update::EffortChoices(result));
            press(&mut app, KeyCode::Enter);
            assert!(app.frame((36, 16)).live.join("\n").contains(message));
            assert_eq!(sent.borrow().len(), before + 1);
            press(&mut app, KeyCode::Esc);
            press(&mut app, KeyCode::Esc);
            press(&mut app, KeyCode::Esc);
            assert_eq!(selection(&app), answer);
        }

        for stale in [false, true] {
            typed(&mut app, "/effort");
            press(&mut app, KeyCode::Enter);
            app.apply(Update::EffortChoices(Ok(
                crate::client::configure::EffortChoices {
                    model: "relay / reasoner".into(),
                    current: Some("high".into()),
                    choices: vec!["low".into(), "high".into(), "none".into()],
                },
            )));
            let frame = app.frame((36, 16));
            assert!(
                frame.overlay.is_none(),
                "effort uses the inline AskUser location"
            );
            assert!(frame.live.join("\n").contains("› 2 (•) high"));
            assert!(frame.live.iter().all(|row| width_of(row) <= 36));
            if stale {
                app.apply(Update::Ready(Configuration {
                    catalog_provider_id: None,
                    provider_id: "relay".into(),
                    model_id: "other".into(),
                    model_preferences: None,
                    auto_compact_window: None,
                    auto_compact_window_explicit: false,
                    capability_snapshot: None,
                }));
            }
            let before = sent.borrow().len();
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Enter);
            assert_eq!(selection(&app), answer);
            if stale {
                assert_eq!(sent.borrow().len(), before);
                assert!(app.notice.as_ref().unwrap().0.contains("/effort"));
            } else {
                assert!(
                    matches!(sent.borrow().last(), Some(Command::Configure { text, .. }) if text == "/effort none")
                );
            }
        }
        assert!(!sent.borrow().iter().any(|command| matches!(
            command,
            Command::AskAnswers { .. } | Command::AskCancel { .. } | Command::SelectModel { .. }
        )));
    }
}

pub(super) fn session_with_queue(
    running: bool,
    queued: &[(&str, &str)],
) -> (
    App,
    std::rc::Rc<std::cell::RefCell<Vec<Command>>>,
    tempfile::TempDir,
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
    app.apply(Update::Snapshot(Box::new(ViewSnapshot {
        session_id: "s1".into(),
        projection_id: 7,
        focus: "main".into(),
        running,
        queued: queued
            .iter()
            .map(|(id, text)| crate::model::view::QueuedInput {
                id: (*id).into(),
                text: (*text).into(),
                display: None,
                held: true,
                recallable: true,
            })
            .collect(),
        ..ViewSnapshot::default()
    })));
    (app, sent, home)
}

#[test]
pub(super) fn queue_display_keeps_applied_inputs_only_in_the_transcript() {
    use crate::ui::render::panel::strip_escapes;

    for locale in [i18n::Locale::En, i18n::Locale::ZhCn] {
        i18n::set(locale);
        for fullscreen in [false, true] {
            for width in [44, 100] {
                let (mut app, _sent, _home) = session_with_queue(
                    true,
                    &[("applied", "find the leak"), ("held", "then add a test")],
                );
                app.fullscreen = fullscreen;
                let mut snapshot = app.snapshot.as_ref().unwrap().clone();
                snapshot.rows = vec![message(true)];
                snapshot.queued[0].held = false;
                snapshot.queued[0].recallable = false;
                let mut draw = |snapshot: &ViewSnapshot| {
                    app.apply(Update::Snapshot(Box::new(snapshot.clone())));
                    let frame = app.frame((width, 30));
                    let rendered = app.reflow_history(width as usize).join("\n")
                        + "\n"
                        + &frame.live.join("\n");
                    strip_escapes(&rendered)
                };
                let mixed = draw(&snapshot);
                assert!(
                    mixed.contains(&tf("Queue ({count})", &[("count", "1")])),
                    "{mixed}"
                );
                assert_eq!(mixed.matches("find the leak").count(), 1, "{mixed}");
                assert!(mixed.contains("then add a test"), "{mixed}");
                snapshot.queued.pop();
                let applied = draw(&snapshot);
                assert!(!applied.contains(t("Queue")), "{applied}");
                assert!(!applied.contains(t("Unread")), "{applied}");
                assert_eq!(applied.matches("find the leak").count(), 1, "{applied}");
                snapshot.running = false;
                snapshot.rows.push(stopped());
                let idle = draw(&snapshot);
                assert!(!idle.contains(t("Queue")), "{idle}");
                assert_eq!(idle.matches("find the leak").count(), 1, "{idle}");
                assert!(!idle.contains(t("Unread")), "{idle}");
                snapshot.running = true;
                let resumed = draw(&snapshot);
                assert!(!resumed.contains(t("Unread")), "{resumed}");
                snapshot.running = false;
                snapshot.queued.clear();
                snapshot.rows[0] = message(false);
                let consumed = draw(&snapshot);
                assert!(!consumed.contains(t("Unread")), "{consumed}");
                assert_eq!(consumed.matches("find the leak").count(), 1, "{consumed}");
            }
        }
    }
    i18n::set(i18n::Locale::En);
}

#[test]
pub(super) fn choosing_goal_completes_before_dispatch_in_both_modes() {
    for fullscreen in [false, true] {
        for query in ["/go", "/goal"] {
            for selection in [KeyCode::Enter, KeyCode::Tab] {
                for (objective, expected) in [
                    ("", crate::model::goal::Request::Show),
                    (
                        "fix the failing build",
                        crate::model::goal::Request::Objective("fix the failing build".into()),
                    ),
                ] {
                    let (mut app, sent, _home) = session_with_queue(false, &[]);
                    app.fullscreen = fullscreen;
                    typed(&mut app, query);
                    press(&mut app, selection);
                    assert!(sent.borrow().is_empty(), "selection must not dispatch");
                    assert_eq!(app.composer.text(), "/goal ");
                    assert!(!app.composer.palette_open());
                    typed(&mut app, objective);
                    press(&mut app, KeyCode::Enter);
                    assert!(matches!(
                        sent.borrow().as_slice(),
                        [Command::Goal { request, .. }] if *request == expected
                    ));
                    assert!(app.composer.is_empty());
                }
            }
        }
    }
}

#[test]
pub(super) fn every_loop_form_completes_then_dispatches_its_request_in_both_modes() {
    for fullscreen in [false, true] {
        for (words, expected) in [
            ("", crate::model::loop_view::Request::Show),
            (
                "check the deploy",
                crate::model::loop_view::Request::Start {
                    prompt: "check the deploy".into(),
                    every_seconds: None,
                },
            ),
            (
                "5m check the deploy",
                crate::model::loop_view::Request::Start {
                    prompt: "check the deploy".into(),
                    every_seconds: Some(300),
                },
            ),
            ("stop", crate::model::loop_view::Request::Stop(None)),
            (
                "7f2",
                crate::model::loop_view::Request::Stop(Some("7f2".into())),
            ),
        ] {
            let (mut app, sent, _home) = session_with_queue(false, &[]);
            app.fullscreen = fullscreen;
            typed(&mut app, "/loop");
            press(&mut app, KeyCode::Enter);
            assert_eq!(app.composer.text(), "/loop ");
            if words == "7f2" {
                typed(&mut app, "stop ");
            }
            typed(&mut app, words);
            press(&mut app, KeyCode::Enter);
            assert!(
                matches!(
                    sent.borrow().as_slice(),
                    [Command::Loop { request, .. }] if *request == expected
                ),
                "{words:?} dispatches {expected:?}"
            );
            assert!(app.composer.is_empty());
        }
    }
}

#[test]
pub(super) fn a_command_that_needs_its_argument_refuses_a_bare_submission() {
    for (command, needed) in [
        ("/rename", "/rename needs <title>"),
        ("/branch", "/branch needs <prompt>"),
    ] {
        let (mut app, sent, _home) = session_with_queue(false, &[]);
        typed(&mut app, command);
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Enter);
        assert!(
            sent.borrow().is_empty(),
            "{command} alone dispatches nothing"
        );
        let frame = app.frame((100, 16)).live.join("\n");
        assert!(
            frame.contains(needed),
            "{command} alone prints {needed}: {frame}"
        );
    }
}

#[test]
pub(super) fn an_unreadable_loop_form_prints_usage_and_dispatches_nothing() {
    let (mut app, sent, _home) = session_with_queue(false, &[]);
    typed(&mut app, "/loop stop two words");
    press(&mut app, KeyCode::Enter);
    assert!(sent.borrow().is_empty(), "no command is dispatched");
    assert!(
        app.reports.iter().any(
            |block| matches!(block, Block::Status { text, .. } if text.contains("Usage: /loop"))
        ),
        "the usage is printed"
    );
}

pub(super) fn describe(commands: &[Command]) -> Vec<String> {
    commands
        .iter()
        .map(|command| match command {
            Command::Submit { text, mode, .. } => format!("submit:{}:{}", mode.as_str(), text),
            Command::InputControl { input_id, action } => format!("{action}:{input_id}"),
            Command::Stop { .. } => "stop".into(),
            Command::SubmitNow { .. } => "submit-now".into(),
            _ => "other".into(),
        })
        .collect()
}

#[test]
pub(super) fn repeated_tab_in_the_palette_only_completes() {
    let key = |code| InputEvent::Key(crate::ui::terminal::KeyEvent::new(code, Modifiers::NONE));
    for fullscreen in [false, true] {
        let (mut app, sent, _home) = session_with_queue(false, &[]);
        app.fullscreen = fullscreen;
        assert!(matches!(
            app.handle(key(KeyCode::Char('/'))),
            Outcome::Continue
        ));
        for _ in 0..3 {
            assert!(matches!(app.handle(key(KeyCode::Tab)), Outcome::Continue));
            assert_eq!(app.composer.text(), "/new");
        }
        assert!(sent.borrow().is_empty(), "Tab ran nothing");

        let (mut app, sent, _home) = session_with_queue(false, &[]);
        app.fullscreen = fullscreen;
        typed(&mut app, "/ke");
        assert!(matches!(app.handle(key(KeyCode::Tab)), Outcome::Continue));
        assert_eq!(app.composer.text(), "/keys");
        assert!(sent.borrow().is_empty(), "the key bindings did not open");
    }
}

#[test]
pub(super) fn a_steered_message_shows_in_the_running_turn_without_a_notice() {
    use crate::projection::Projection;
    use serde_json::json;

    let event =
        |value: serde_json::Value| -> crate::wire::Event { serde_json::from_value(value).unwrap() };
    let mut projection = Projection::default();
    projection.set_running(true);
    projection.apply(
        "main",
        &event(json!({
            "id": "steered", "sequence": 9, "create_at": 1000,
            "type": "input", "name": "message",
            "data": {"user": {"content": [{"type": "text", "text": "steer this"}]}, "mode": "steer"},
        })),
    );
    projection.apply(
        "main",
        &event(json!({
            "id": "steer-ok", "sequence": 10, "create_at": 1000,
            "type": "input", "name": "applied",
            "data": {"input_id": "steered", "mode": "steer"},
        })),
    );
    let rows = projection.snapshot().rows;
    assert_eq!(
        rows.iter().map(|row| row.text.as_str()).collect::<Vec<_>>(),
        ["steer this"],
        "a steered message is a transcript row while the turn runs"
    );
    assert!(rows[0].pending, "the model has not consumed it yet");

    let mut drawn = Drawn::new((72, 20), Some(0), false);
    show(&mut drawn, rows);
    assert!(
        drawn.transcript().contains("steer this"),
        "the frame shows the steered message at once: {}",
        drawn.transcript()
    );

    let mut queued = Projection::default();
    queued.set_running(true);
    queued.apply(
        "main",
        &event(json!({
            "id": "held", "sequence": 11, "create_at": 1000,
            "type": "input", "name": "message",
            "data": {"user": {"content": [{"type": "text", "text": "hold this"}]}, "mode": "queue"},
        })),
    );
    assert!(
        queued.snapshot().rows.is_empty(),
        "a queued message waits for the turn to end, so the notice tells the operator where it went"
    );
    assert!(queued.snapshot().queued[0].held);
}

#[test]
pub(super) fn the_default_send_mode_is_steer_unless_queue_was_saved() {
    for (saved, expected) in [
        (None, SubmitMode::Steer),
        (Some("queue"), SubmitMode::Queue),
        (Some("steer"), SubmitMode::Steer),
        (Some("Queue"), SubmitMode::Steer),
        (Some("unknown"), SubmitMode::Steer),
    ] {
        let home = tempfile::tempdir().unwrap();
        if let Some(value) = saved {
            assert_eq!(
                crate::ui::config::write(home.path(), DEFAULT_SEND_MODE_KEY, value.into()),
                None
            );
        }
        let theme = test_theme();
        let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut app = App::new(
            Box::new(Recorder(sent.clone())),
            MarkdownRenderer::new(&theme),
            theme.palette.clone(),
            home.path().to_path_buf(),
            "/work".into(),
        );
        assert_eq!(app.default_send_mode, expected, "saved {saved:?}");
        app.apply(Update::Snapshot(Box::new(ViewSnapshot {
            session_id: "s1".into(),
            projection_id: 7,
            focus: "main".into(),
            running: true,
            ..ViewSnapshot::default()
        })));
        typed(&mut app, "follow up");
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            describe(&sent.take()),
            [format!("submit:{}:follow up", expected.as_str())],
            "saved {saved:?}"
        );

        app.open_settings(Setting::DefaultSendMode);
        let row = app
            .frame((110, 40))
            .live
            .into_iter()
            .find(|row| row.contains("Default send mode"))
            .unwrap_or_else(|| panic!("no settings row: saved {saved:?}"));
        assert!(
            row.contains(expected.as_str()),
            "the row shows the value in force, saved {saved:?}: {row}"
        );
    }
}

#[test]
pub(super) fn default_send_mode_switches_draft_keys_and_survives_reopen() {
    let ctrl_s = InputEvent::Key(KeyEvent::new(KeyCode::Char('s'), Modifiers::CTRL));
    for fullscreen in [false, true] {
        let (mut app, sent, home) = session_with_queue(true, &[("a", "held")]);
        app.fullscreen = fullscreen;
        typed(&mut app, "queue");
        app.handle(InputEvent::Key(KeyEvent::new(
            KeyCode::Enter,
            Modifiers::ALT,
        )));
        typed(&mut app, "me");
        assert!(sent.borrow().is_empty(), "Alt+Enter must insert a newline");
        press(&mut app, KeyCode::Enter);
        typed(&mut app, "queue me");
        app.handle(ctrl_s.clone());
        assert_eq!(
            describe(&sent.take()),
            ["submit:steer:queue\nme", "submit:queue:queue me"],
            "unset means steer, and Ctrl+S sends the other mode"
        );

        app.open_settings(Setting::DefaultSendMode);
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Esc);
        assert!(
            app.frame((110, 30))
                .live
                .join("\n")
                .contains(&tf(QUEUE_HINT, &[("key", "Ctrl+S")])),
            "a saved queue steers an empty draft with Ctrl+S"
        );
        app.run_command("keys", "");
        assert!(matches!(
            app.reports.last(),
            Some(Block::Status { text, .. }) if text.contains("Enter queue · Ctrl+S steer")
        ));
        press(&mut app, KeyCode::Enter);
        typed(&mut app, "queue by default");
        press(&mut app, KeyCode::Enter);
        typed(&mut app, "steer this one");
        app.handle(ctrl_s.clone());
        assert_eq!(
            describe(&sent.take()),
            [
                "steer:a",
                "submit:queue:queue by default",
                "submit:steer:steer this one"
            ],
            "queue mode steers the oldest queued from an empty draft, queues a draft\n                 and steers the same draft back with Ctrl+S"
        );

        let theme = test_theme();
        let mut reopened = App::new(
            Box::new(Recorder(sent.clone())),
            MarkdownRenderer::new(&theme),
            theme.palette,
            home.path().to_path_buf(),
            "/work".into(),
        );
        reopened.fullscreen = fullscreen;
        typed(&mut reopened, "idle");
        press(&mut reopened, KeyCode::Enter);
        reopened.apply(Update::Snapshot(Box::new(app.snapshot.take().unwrap())));
        typed(&mut reopened, "running");
        press(&mut reopened, KeyCode::Enter);
        assert_eq!(
            describe(&sent.take()),
            ["submit:queue:idle", "submit:queue:running"],
            "the saved queue applies to both an idle and a running draft"
        );
    }
}

#[test]
pub(super) fn home_tool_mode_row_edits_the_mode_remembered_for_new_sessions() {
    let home = tempfile::tempdir().unwrap();
    assert_eq!(
        crate::ui::config::write(home.path(), "tool_mode", "codemode".into()),
        None
    );
    let theme = test_theme();
    let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let mut app = App::new(
        Box::new(Recorder(sent.clone())),
        MarkdownRenderer::new(&theme),
        theme.palette.clone(),
        home.path().to_path_buf(),
        "/work".into(),
    );
    assert!(app.session_id.is_empty(), "Home has no Session");
    assert_eq!(
        app.tool_mode, "codemode",
        "the row starts from the saved mode"
    );

    app.open_settings(Setting::ToolMode);
    let row = |app: &mut App| {
        app.frame((110, 40))
            .live
            .into_iter()
            .find(|row| row.contains("Tool mode"))
            .unwrap_or_else(|| panic!("no tool mode row"))
    };
    let shown = row(&mut app);
    assert!(
        shown.contains("Code Mode") && !shown.contains("(unavailable)"),
        "the saved mode shows before availability is known: {shown}"
    );

    press(&mut app, KeyCode::Enter);
    match sent.borrow().last() {
        Some(Command::SetToolMode { mode, session }) => {
            assert_eq!(mode.as_str(), "shell");
            assert_eq!(session, &Origin::Home);
        }
        _ => panic!("Home's tool mode switch reaches the host"),
    }
    assert_eq!(
        crate::ui::config::read(home.path(), "tool_mode"),
        Some("codemode".into()),
        "the host saves the Home choice, not the UI"
    );
    assert_eq!(
        crate::client::configure::save_tool_mode(home.path(), "shell"),
        None
    );
    app.apply(Update::ToolMode {
        mode: "shell".into(),
        effective: "shell".into(),
        available: vec!["normal".into(), "codemode".into(), "shell".into()],
        saved: false,
    });
    assert_eq!(
        crate::ui::config::read(home.path(), "tool_mode"),
        Some("shell".into()),
        "the choice is remembered for the next Session"
    );
    assert!(
        row(&mut app).contains("Shell"),
        "the row shows the remembered choice"
    );
}

#[test]
pub(super) fn home_tool_mode_marks_a_saved_mode_the_daemon_cannot_serve() {
    let home = tempfile::tempdir().unwrap();
    assert_eq!(
        crate::ui::config::write(home.path(), "tool_mode", "shell".into()),
        None
    );
    let theme = test_theme();
    let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let mut app = App::new(
        Box::new(Recorder(sent.clone())),
        MarkdownRenderer::new(&theme),
        theme.palette.clone(),
        home.path().to_path_buf(),
        "/work".into(),
    );
    app.open_settings(Setting::ToolMode);
    let row = |app: &mut App| {
        app.frame((110, 40))
            .live
            .into_iter()
            .find(|row| row.contains("Tool mode"))
            .unwrap_or_else(|| panic!("no tool mode row"))
    };
    app.apply(Update::ToolMode {
        mode: "shell".into(),
        effective: "shell".into(),
        available: vec!["normal".into()],
        saved: false,
    });
    assert!(
        row(&mut app).contains("Shell (unavailable)"),
        "the daemon's advertised modes mark the saved choice"
    );

    app.apply(Update::PermissionsUnknown);
    assert!(
        row(&mut app).contains("Shell (unavailable)"),
        "an unknown permission policy keeps the remembered choice"
    );

    press(&mut app, KeyCode::Enter);
    match sent.borrow().last() {
        Some(Command::SetToolMode { mode, session }) => {
            assert_eq!(mode.as_str(), "normal");
            assert_eq!(session, &Origin::Home);
        }
        _ => panic!("the Home switch reaches the host"),
    }
    assert_eq!(
        crate::client::configure::save_tool_mode(home.path(), "normal"),
        None
    );
    app.apply(Update::ToolMode {
        mode: "normal".into(),
        effective: "normal".into(),
        available: vec!["normal".into()],
        saved: false,
    });

    let restarted = App::new(
        Box::new(Idle),
        MarkdownRenderer::new(&theme),
        theme.palette.clone(),
        home.path().to_path_buf(),
        "/work".into(),
    );
    assert_eq!(
        restarted.tool_mode, "normal",
        "the Home choice survives a restart"
    );
}

#[test]
pub(super) fn a_tool_mode_update_shows_nothing_new_until_it_succeeds() {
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
    app.session_id = "s1".into();
    app.apply(Update::ToolMode {
        mode: "codemode".into(),
        effective: "normal".into(),
        available: vec!["normal".into()],
        saved: false,
    });
    app.open_settings(Setting::ToolMode);
    press(&mut app, KeyCode::Enter);
    match sent.borrow().last() {
        Some(Command::SetToolMode { mode, session }) => {
            assert_eq!(mode.as_str(), "shell");
            assert_eq!(session, &Origin::Session("s1".into()));
        }
        _ => panic!("the Session switch reaches the host"),
    }
    let row = |app: &mut App| {
        app.frame((110, 40))
            .live
            .into_iter()
            .find(|row| row.contains("Tool mode"))
            .unwrap_or_else(|| panic!("no tool mode row"))
    };
    assert!(
        row(&mut app).contains("Code Mode (unavailable) → Normal"),
        "the row still shows the last successful pair"
    );
    app.apply(Update::Notice("tool mode: the daemon refused".into()));
    assert!(
        row(&mut app).contains("Code Mode (unavailable) → Normal"),
        "a refused update leaves the pair as it was"
    );
}

#[test]
pub(super) fn returning_home_starts_the_tool_mode_row_from_the_saved_default() {
    let home = tempfile::tempdir().unwrap();
    assert_eq!(
        crate::ui::config::write(home.path(), "tool_mode", "normal".into()),
        None
    );
    let theme = test_theme();
    let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let mut app = App::new(
        Box::new(Recorder(sent.clone())),
        MarkdownRenderer::new(&theme),
        theme.palette.clone(),
        home.path().to_path_buf(),
        "/work".into(),
    );
    app.session_id = "s1".into();
    app.apply(Update::ToolMode {
        mode: "shell".into(),
        effective: "shell".into(),
        available: vec!["normal".into(), "shell".into()],
        saved: false,
    });
    assert_eq!(app.tool_mode, "shell");

    app.switch_session(String::new(), SwitchKind::New);
    assert_eq!(
        app.tool_mode, "normal",
        "Home starts from the saved default"
    );
    assert_eq!(app.tool_mode_effective, "normal");

    app.open_settings(Setting::ToolMode);
    let row = app
        .frame((110, 40))
        .live
        .into_iter()
        .find(|row| row.contains("Tool mode"))
        .unwrap_or_else(|| panic!("no tool mode row"));
    assert!(
        row.contains("Normal") && !row.contains("Shell"),
        "the first Home frame shows the saved default: {row}"
    );
    press(&mut app, KeyCode::Enter);
    match sent.borrow().last() {
        Some(Command::SetToolMode { mode, session }) => {
            assert_eq!(mode.as_str(), "codemode");
            assert_eq!(session, &Origin::Home);
        }
        _ => panic!("the Home switch starts from the saved default"),
    }
    assert_eq!(
        crate::ui::config::read(home.path(), "tool_mode"),
        Some("normal".into()),
        "the UI only sends the Home choice; the host saves it"
    );
}

#[test]
pub(super) fn a_tall_report_opens_at_its_heading() {
    let mut drawn = Drawn::new((80, 24), None, true);
    drawn.app.fullscreen = true;
    drawn.app.run_command("keys", "");
    drawn.draw();
    let id = drawn.app.dropped + drawn.app.history.len() - 1;
    assert!(
        matches!(&drawn.app.history[id - drawn.app.dropped], Block::Status { text, .. }
            if text.starts_with("Application keys")),
        "the report opens with its heading"
    );
    assert_eq!(
        drawn.app.jump,
        Some(Jump::ShowTall(id)),
        "a tall report asks the view for its first row"
    );
}

#[test]
pub(super) fn a_tall_report_opens_at_its_heading_in_the_view() {
    let mut drawn = Drawn::new((80, 24), None, true);
    drawn.app.fullscreen = true;
    drawn.app.run_command("keys", "");
    let mut full = crate::ui::render::fullscreen::FullScreen::new((80, 24), false);
    let frame = drawn.app.frame((80, 24));
    full.render(&frame, (80, 24), &drawn.app.palette, &drawn.app);
    let jump = drawn.app.jump.take().expect("the report's jump");
    apply_jump(&mut full, &drawn.app, jump);
    let frame = drawn.app.frame((80, 24));
    let bytes = full.render(&frame, (80, 24), &drawn.app.palette, &drawn.app);
    let mut emu = crate::ui::render::testterm::Emu::new(80, 24);
    emu.feed(&bytes);
    let rows = emu.rows_text().join("\n");
    assert!(
        rows.contains("Application keys"),
        "the report's heading is drawn: {rows}"
    );
}

#[test]
pub(super) fn send_now_keeps_recalled_messages_apart_on_an_empty_draft() {
    let ctrl_enter = || InputEvent::Key(KeyEvent::new(KeyCode::Enter, Modifiers::CTRL));
    let (mut app, sent, _home) = session_with_queue(true, &[("a", "first"), ("b", "second")]);
    app.handle(ctrl_enter());
    assert_eq!(
        describe(&sent.borrow()),
        ["withdraw:a", "withdraw:b", "submit-now"]
    );
    for text in ["first", "second"] {
        app.apply(Update::Withdrawn(dim_agent_types::UserInput {
            content: vec![dim_agent_types::ContentBlock::Text { text: text.into() }],
        }));
    }
    assert_eq!(app.composer.text(), "first\nsecond");
    app.apply(Update::Stopped { error: None });
    assert_eq!(
        describe(&sent.borrow()[3..]),
        ["submit:queue:first\nsecond"],
        "the two recalled messages stay on their own lines"
    );
}
