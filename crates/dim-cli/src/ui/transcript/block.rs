use std::sync::Arc;

use crate::model::shell::ShellRun;
use crate::model::view::{
    CompactionPartSize, CompactionState, PlanRecovery, RowKind, RowTone, ViewRow,
};
use crate::ui::transcript::tool_group::{Detail, ToolGroup, project_group};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookRow {
    Context,
    FollowUp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Muted,
    Warning,
    Danger,
}

#[derive(Debug, Clone)]
pub enum Block {
    Banner,
    User {
        text: String,
        display: Option<String>,
        cut: Option<u64>,
        branch: Option<String>,
        pending: bool,
    },
    Shell(ShellRun),
    Hook {
        row: HookRow,
        body: String,
        expanded: bool,
    },
    Assistant(String),
    MemberResult {
        label: Option<String>,
        body: String,
        expanded: bool,
    },
    Thinking {
        source_id: String,
        text: String,
        excerpt: String,
        elapsed_ms: Option<u64>,
        expanded: bool,
        streamed: bool,
    },
    ToolGroup(ToolGroup),
    Compaction {
        state: CompactionState,
        text: std::sync::Arc<str>,
        detail: Option<crate::model::view::CompactionDetail>,
        target: Option<crate::model::view::CompactionTarget>,
        branch: Option<String>,
        missing_sections: Vec<String>,
        insufficient: Vec<CompactionPartSize>,
        expanded: bool,
    },
    Error {
        text: String,
        details: Option<crate::model::view::FailureDetail>,
        plan_links: Vec<(&'static str, String)>,
        reportable: bool,
        expanded: bool,
    },
    Status {
        text: String,
        tone: Tone,
    },
    AccountUsage(crate::model::session::Usage),
    Failure(String),
    Boundary(String),
    Note(String),
    LoadMore(usize),
    Line {
        id: String,
        text: String,
    },
}

pub fn project_row(
    rows: &[Arc<ViewRow>],
    index: usize,
    detail: Detail,
    issuer: Option<&str>,
) -> Block {
    let row = &rows[index];
    if let Some(id) = &row.line {
        return Block::Line {
            id: id.clone(),
            text: row.text.clone(),
        };
    }
    match row.kind {
        RowKind::UserMessage => Block::User {
            text: row.text.clone(),
            display: row.display.clone(),
            cut: row.cut,
            branch: row.branch_id.clone(),
            pending: row.pending,
        },
        RowKind::Shell => ShellRun::parse(&row.text).map_or_else(
            || Block::User {
                text: row.text.clone(),
                display: row.display.clone(),
                cut: row.cut,
                branch: row.branch_id.clone(),
                pending: row.pending,
            },
            Block::Shell,
        ),
        RowKind::HookContext | RowKind::HookFollowUp => Block::Hook {
            row: if row.kind == RowKind::HookContext {
                HookRow::Context
            } else {
                HookRow::FollowUp
            },
            body: row.text.clone(),
            expanded: detail == Detail::Expanded,
        },
        RowKind::AssistantMessage => Block::Assistant(row.text.clone()),
        RowKind::MemberResult => Block::MemberResult {
            label: row.display.clone(),
            body: row.text.clone(),
            expanded: false,
        },
        RowKind::Thinking => Block::Thinking {
            source_id: row.row_id.clone(),
            text: row.text.clone(),
            excerpt: row.display.clone().unwrap_or_default(),
            elapsed_ms: row.elapsed_ms,
            expanded: detail == Detail::Expanded,
            streamed: false,
        },
        RowKind::ToolCall => Block::ToolGroup(project_group(&group_rows(rows, index), detail)),
        RowKind::Compaction => match &row.compaction {
            Some(compaction) => Block::Compaction {
                state: compaction.state,
                text: compaction.text.clone(),
                detail: compaction.detail.clone(),
                target: None,
                branch: row.branch_id.clone(),
                missing_sections: compaction.missing_sections.clone(),
                insufficient: compaction.insufficient.clone(),
                expanded: detail == Detail::Expanded,
            },
            None => Block::Status {
                text: row.text.clone(),
                tone: Tone::Muted,
            },
        },
        RowKind::Error => Block::Error {
            text: row.text.clone(),
            details: row.failure.clone(),
            plan_links: row
                .failure
                .as_ref()
                .and_then(|failure| failure.plan_recovery)
                .map_or_else(Vec::new, |plan| plan_links(plan, issuer)),
            reportable: row.reportable,
            expanded: detail != Detail::Collapsed,
        },
        RowKind::StreamingAssistant | RowKind::Status | RowKind::Other => Block::Status {
            text: if row.text == crate::model::view::INTERRUPT_REASON {
                crate::ui::i18n::t(crate::model::view::INTERRUPT_REASON).to_owned()
            } else {
                row.text.clone()
            },
            tone: match row.tone {
                Some(RowTone::Danger) => Tone::Danger,
                Some(RowTone::Warning) => Tone::Warning,
                None => Tone::Muted,
            },
        },
    }
}

pub(crate) fn plan_links(plan: PlanRecovery, issuer: Option<&str>) -> Vec<(&'static str, String)> {
    let entries: &[(&str, &str, &str)] = match plan {
        PlanRecovery::Exhausted => &[
            (
                "Buy top-up pack",
                "DIMCODE_ACCOUNT_PLAN_URL",
                "subscription",
            ),
            ("Upgrade plan", "DIMCODE_ACCOUNT_PRICING_URL", "pricing"),
        ],
        PlanRecovery::Expired => &[
            (
                "Renew current plan",
                "DIMCODE_ACCOUNT_PLAN_URL",
                "subscription",
            ),
            (
                "Choose another plan",
                "DIMCODE_ACCOUNT_PRICING_URL",
                "pricing",
            ),
        ],
        PlanRecovery::NoSubscription => &[(
            "Subscribe to a plan",
            "DIMCODE_ACCOUNT_PRICING_URL",
            "pricing",
        )],
        PlanRecovery::RenewOrUpgrade => {
            &[("Renew / upgrade", "DIMCODE_ACCOUNT_PRICING_URL", "pricing")]
        }
    };
    let issuer = issuer
        .unwrap_or_else(|| crate::commands::login::account_directory())
        .trim_end_matches('/');
    entries
        .iter()
        .map(|&(label, env, page)| {
            let url = std::env::var(env)
                .ok()
                .and_then(|value| {
                    let value = value.trim();
                    if value.chars().any(|c| c.is_control() || c.is_whitespace()) {
                        return None;
                    }
                    let url = url::Url::parse(value).ok()?;
                    (matches!(url.scheme(), "http" | "https") && url.host().is_some())
                        .then(|| url.into())
                })
                .unwrap_or_else(|| format!("{issuer}/console/{page}"));
            (label, url)
        })
        .collect()
}

pub fn opens_group(rows: &[Arc<ViewRow>], index: usize) -> bool {
    let row = &rows[index];
    row.kind == RowKind::ToolCall
        && (index == 0 || {
            let previous = &rows[index - 1];
            previous.kind != RowKind::ToolCall || previous.batch != row.batch
        })
}

pub fn group_rows(rows: &[Arc<ViewRow>], index: usize) -> Vec<&ViewRow> {
    let batch = &rows[index].batch;
    std::iter::once(&*rows[index])
        .chain(
            rows[index + 1..]
                .iter()
                .map(|row| &**row)
                .take_while(|row| row.kind == RowKind::ToolCall && &row.batch == batch),
        )
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::view::CompactionView;
    use crate::ui::render::markdown::MarkdownRenderer;
    use crate::ui::theme::{Appearance, ColorMode, Theme};
    use crate::ui::transcript::blocks::render_block;
    use crate::ui::transcript::tool_group::{State, render_group};
    use serde_json::json;

    fn row(kind: RowKind, text: &str) -> ViewRow {
        ViewRow {
            failure: None,
            reportable: false,
            review: None,
            row_id: "r".into(),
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
        }
    }

    #[test]
    fn unknown_and_streaming_rows_draw_as_muted_status() {
        for kind in [RowKind::Other, RowKind::StreamingAssistant, RowKind::Status] {
            let block = project_row(&shared(&[row(kind, "x")]), 0, Detail::Collapsed, None);
            assert!(matches!(
                block,
                Block::Status {
                    tone: Tone::Muted,
                    ..
                }
            ));
        }
    }

    #[test]
    fn status_tone_follows_the_row() {
        let mut warn = row(RowKind::Status, "x");
        warn.tone = Some(RowTone::Warning);
        assert!(matches!(
            project_row(&shared(&[warn]), 0, Detail::Collapsed, None),
            Block::Status {
                tone: Tone::Warning,
                ..
            }
        ));
    }

    fn shared(rows: &[ViewRow]) -> Vec<Arc<ViewRow>> {
        rows.iter().cloned().map(Arc::new).collect()
    }

    fn call(name: &str, input: serde_json::Value, result: Option<&str>) -> ViewRow {
        let mut call = row(RowKind::ToolCall, "");
        call.row_id = format!("c-{name}-{}", input);
        call.tool_name = Some(name.into());
        call.tool_input = Some(input);
        call.batch = Some("r1".into());
        call.result_text = result.map(str::to_owned);
        call
    }

    fn drawn(rows: &[ViewRow], detail: Detail, width: usize) -> Vec<String> {
        let theme = Theme::system(ColorMode::TrueColor, Appearance::Dark, None);
        let Block::ToolGroup(group) = project_row(&shared(rows), 0, detail, None) else {
            panic!("not a group");
        };
        render_group(&group, width, &theme.palette, crate::ui::text::RUNNING_MARK)
            .iter()
            .map(|r| {
                let mut out = String::new();
                let mut skip = false;
                for c in r.chars() {
                    match (skip, c) {
                        (false, '\x1b') => skip = true,
                        (true, 'm') => skip = false,
                        (false, c) => out.push(c),
                        _ => {}
                    }
                }
                out
            })
            .collect()
    }

    fn drawn_fullscreen(rows: &[ViewRow], detail: Detail, width: usize) -> Vec<String> {
        let theme = Theme::system(ColorMode::TrueColor, Appearance::Dark, None);
        let rows: Vec<&ViewRow> = rows.iter().collect();
        let group =
            crate::ui::transcript::tool_group::project_fullscreen_group(&rows, detail, None);
        plain(render_group(
            &group,
            width,
            &theme.palette,
            crate::ui::text::RUNNING_MARK,
        ))
    }

    fn plain(rows: Vec<String>) -> Vec<String> {
        rows.iter()
            .map(|row| {
                let mut out = String::new();
                let mut skip = false;
                for c in row.chars() {
                    match (skip, c) {
                        (false, '\x1b') => skip = true,
                        (true, 'm') => skip = false,
                        (false, c) => out.push(c),
                        _ => {}
                    }
                }
                out
            })
            .collect()
    }

    #[test]
    fn the_calls_of_one_request_are_one_group() {
        let mut rows = vec![
            call("exec", json!({ "command": "npm test" }), Some("1 failing")),
            call("grep", json!({ "pattern": "TODO" }), Some("ok")),
            call("read", json!({ "path": "/repo/a.ts" }), Some("ok")),
        ];
        rows[0].result_is_error = true;
        let mut other = call("read", json!({ "path": "b.ts" }), Some("ok"));
        other.batch = Some("r2".into());
        rows.push(other);
        let published = shared(&rows);
        assert!(opens_group(&published, 0));
        assert!(!opens_group(&published, 1) && !opens_group(&published, 2));
        assert!(
            opens_group(&published, 3),
            "another request opens its own group"
        );
        assert_eq!(group_rows(&published, 0).len(), 3);
        assert_eq!(
            drawn(&rows, Detail::Collapsed, 80),
            ["✓ Ran 1 command, ran 1 search, read 1 file · 1 failed · npm"]
        );
    }

    #[test]
    fn collapsed_commands_show_only_program_names_in_mixed_groups() {
        let mut rows = vec![call(
            "exec",
            json!({"command": "\nTOKEN='private value' \"/opt/My Tools/python\" - <<'PY'\nprint('script body')\nPY"}),
            Some("private output"),
        )];
        assert_eq!(
            drawn(&rows, Detail::Collapsed, 100),
            ["✓ Ran 1 command · python"]
        );
        rows.extend([
            call(
                "bash",
                json!({"command": "python -c 'other body'"}),
                Some("ok"),
            ),
            call(
                "exec",
                json!({"command": "rg private-pattern src/"}),
                Some("private matches"),
            ),
        ]);
        assert_eq!(
            drawn(&rows, Detail::Collapsed, 100),
            ["✓ Ran 2 commands, ran 1 search · python ×2, rg"]
        );
        rows.extend([
            call(
                "web_search",
                json!({"query": "private query"}),
                Some("web results"),
            ),
            call("read", json!({"path": "docs/INDEX.md"}), Some("file body")),
            call(
                "write",
                json!({"path": "src/new.rs", "content": "new body\n"}),
                Some("ok"),
            ),
        ]);
        rows.last_mut().unwrap().diff =
            Some("--- /dev/null\n+++ src/new.rs\n@@ -0,0 +1 @@\n+new body\n".into());
        let header = "✓ Ran 2 commands, ran 2 searches, read 1 file, changed src/new.rs (+1)";
        assert_eq!(
            drawn(&rows, Detail::Collapsed, 160),
            [format!("{header} · python ×2, rg")]
        );
        assert_eq!(drawn(&rows, Detail::Summary, 160)[0], header);
        assert_eq!(drawn(&rows, Detail::Expanded, 160)[0], header);
        for width in 12..120 {
            let lines = drawn(&rows, Detail::Collapsed, width);
            assert_eq!(lines.len(), 1);
            assert!(!lines[0].contains(['▸', '▾']), "{width}: {lines:?}");
            assert!(
                crate::ui::text::display_width(&lines[0]) <= width,
                "{width}: {lines:?}"
            );
        }
        rows[0].pending = true;
        assert!(drawn(&rows, Detail::Collapsed, 160)[0].ends_with(" · python ×2, rg"));
    }

    #[test]
    fn a_single_command_shows_its_title_in_every_detail_mode() {
        let mut rows = [call(
            "exec",
            json!({"command": "cargo check -p dim-cli", "title": "Check the CLI"}),
            Some("ok"),
        )];
        assert_eq!(
            drawn(&rows, Detail::Collapsed, 80),
            ["✓ Check the CLI · cargo"]
        );
        assert_eq!(
            drawn(&rows, Detail::Summary, 80),
            ["✓ Check the CLI", "  ✓ Exec · cargo check -p dim-cli"]
        );
        assert_eq!(
            drawn(&rows, Detail::Expanded, 80),
            ["✓ Check the CLI", "  $ cargo check -p dim-cli", "    ok"]
        );
        rows[0].pending = true;
        assert_eq!(
            drawn(&rows, Detail::Collapsed, 80),
            ["· Check the CLI · cargo"]
        );
    }

    #[test]
    fn a_single_command_title_leads_the_fullscreen_headers() {
        let rows = [call(
            "exec",
            json!({"command": "cargo test -p dim-cli --lib", "title": "Run CLI tests"}),
            Some("ok"),
        )];
        assert_eq!(
            drawn_fullscreen(&rows, Detail::Collapsed, 80),
            ["▸ ✓ Run CLI tests"]
        );
        let expanded = drawn_fullscreen(&rows, Detail::Expanded, 80);
        assert_eq!(expanded[0], "▾ ✓ Run CLI tests");
        assert!(
            expanded[1].contains("$ cargo test -p dim-cli --lib"),
            "{expanded:?}"
        );
    }

    #[test]
    fn a_command_title_keeps_its_case() {
        let rows = [call(
            "exec",
            json!({"command": "cargo check", "title": "check CLI"}),
            Some("ok"),
        )];
        assert_eq!(drawn(&rows, Detail::Collapsed, 80), ["✓ check CLI · cargo"]);
        assert_eq!(drawn(&rows, Detail::Expanded, 80)[0], "✓ check CLI");
        assert_eq!(
            drawn_fullscreen(&rows, Detail::Collapsed, 80),
            ["▸ ✓ check CLI"]
        );
    }

    #[test]
    fn a_shell_execute_title_leads_its_group() {
        let rows = [call(
            "execute",
            json!({"command": "npm test", "title": "Run the tests"}),
            Some("ok"),
        )];
        assert_eq!(
            drawn(&rows, Detail::Collapsed, 80),
            ["✓ Run the tests · npm"]
        );
    }

    #[test]
    fn a_mixed_batch_keeps_its_header_when_a_command_has_a_title() {
        let rows = [
            call(
                "exec",
                json!({"command": "cargo check -p dim-cli"}),
                Some("ok"),
            ),
            call("read", json!({"path": "Cargo.toml"}), Some("manifest")),
        ];
        let mut titled = rows.clone();
        titled[0].tool_input = Some(json!({
            "command": "cargo check -p dim-cli",
            "title": "Check the CLI"
        }));
        let collapsed = drawn(&rows, Detail::Collapsed, 100);
        assert_eq!(collapsed, ["✓ Ran 1 command, read 1 file · cargo"]);
        assert_eq!(drawn(&titled, Detail::Collapsed, 100), collapsed);
        for detail in [Detail::Summary, Detail::Expanded] {
            assert_eq!(drawn(&titled, detail, 100)[0], drawn(&rows, detail, 100)[0]);
        }
    }

    #[test]
    fn a_title_shows_only_its_first_line_and_a_blank_title_falls_back() {
        let titled = [call(
            "exec",
            json!({"command": "npm test", "title": "\n  Run the tests  \nand then some"}),
            Some("ok"),
        )];
        assert_eq!(
            drawn(&titled, Detail::Collapsed, 80),
            ["✓ Run the tests · npm"]
        );
        assert_eq!(drawn(&titled, Detail::Expanded, 80)[0], "✓ Run the tests");
        assert_eq!(
            drawn(&titled, Detail::Summary, 80),
            ["✓ Run the tests", "  ✓ Exec · npm test"]
        );

        let blank = [call(
            "exec",
            json!({"command": "npm test", "title": " \n\t "}),
            Some("ok"),
        )];
        assert_eq!(
            drawn(&blank, Detail::Collapsed, 80),
            ["✓ Ran 1 command · npm"]
        );
        assert_eq!(
            drawn(&blank, Detail::Summary, 80),
            ["✓ Ran 1 command", "  ✓ Exec · npm test"]
        );
    }

    #[test]
    fn a_group_of_several_commands_keeps_its_program_names() {
        let rows = [
            call(
                "exec",
                json!({"command": "npm test", "title": "Run the tests"}),
                Some("ok"),
            ),
            call(
                "bash",
                json!({"command": "npm run build", "title": "Build the app"}),
                Some("ok"),
            ),
        ];
        assert_eq!(
            drawn(&rows, Detail::Collapsed, 80),
            ["✓ Ran 2 commands · npm ×2"]
        );
        assert_eq!(drawn(&rows, Detail::Summary, 80)[0], "✓ Ran 2 commands");
    }

    #[test]
    fn a_read_only_exec_header_names_the_file_it_reads() {
        let single = [call(
            "exec",
            json!({"command": "cat Cargo.toml", "title": "Inspect the manifest"}),
            Some("[package]"),
        )];
        assert_eq!(
            drawn(&single, Detail::Collapsed, 120),
            ["✓ Explored 1 file (Cargo.toml) · cat"]
        );

        let mixed = [
            call(
                "exec",
                json!({"command": "cat Cargo.toml", "title": "Inspect the manifest"}),
                Some("[package]"),
            ),
            call("read", json!({"path": "src/lib.rs"}), Some("ok")),
        ];
        assert_eq!(
            drawn(&mixed, Detail::Collapsed, 120),
            ["✓ Explored 2 files (Cargo.toml, lib.rs) · cat"]
        );

        let unnamed = [call("exec", json!({"command": "cat"}), Some("input"))];
        assert_eq!(
            drawn(&unnamed, Detail::Collapsed, 120),
            ["✓ Explored 1 file · cat"]
        );
    }

    #[test]
    fn a_read_only_block_read_ignores_flag_values_in_the_file_list() {
        for program in ["head", "tail"] {
            let command = format!("{program} -n 5 README.md");
            let rows = [call(
                "exec",
                json!({"command": command, "title": "Peek at the readme"}),
                Some("line"),
            )];
            assert_eq!(
                drawn(&rows, Detail::Collapsed, 120),
                [format!("✓ Explored 1 file (README.md) · {program}")]
            );
            let expanded = drawn(&rows, Detail::Expanded, 120);
            assert!(
                expanded.iter().any(|line| line.contains("Read README.md")),
                "{expanded:?}"
            );
            assert!(
                !expanded
                    .iter()
                    .any(|line| line.contains("Read 5 README.md")),
                "{expanded:?}"
            );
        }
    }

    #[test]
    fn an_explore_header_lists_unique_file_names_and_keeps_parents_on_collisions() {
        let rows = [
            call("read", json!({"path": "crates/a/mod.rs"}), Some("ok")),
            call("read", json!({"path": "crates/a/mod.rs"}), Some("ok")),
            call("read", json!({"path": "src/mod.rs"}), Some("ok")),
            call("read", json!({"path": "README.md"}), Some("ok")),
        ];
        let header = "✓ Explored 3 files (a/mod.rs, src/mod.rs, README.md)";
        assert_eq!(drawn(&rows, Detail::Collapsed, 160), [header]);
        assert_eq!(
            drawn_fullscreen(&rows, Detail::Collapsed, 160),
            [format!("▸ {header}")]
        );

        let search = [call(
            "grep",
            json!({"path": "src/", "pattern": "BranchLifecycle"}),
            Some("  src/lib.rs:1: BranchLifecycle"),
        )];
        assert_eq!(
            drawn(&search, Detail::Collapsed, 120),
            ["✓ Explored 1 search"]
        );
    }

    #[test]
    fn a_narrow_explore_header_drops_names_but_keeps_the_closing_parenthesis() {
        let rows = [
            call("read", json!({"path": "result-4.json"}), Some("ok")),
            call("read", json!({"path": "result-5.json"}), Some("ok")),
            call("read", json!({"path": "result-7.json"}), Some("ok")),
            call("read", json!({"path": "result-9.json"}), Some("ok")),
        ];
        let narrow = drawn(&rows, Detail::Collapsed, 46);
        assert_eq!(narrow.len(), 1, "{narrow:?}");
        assert!(narrow[0].contains("… 3 more"), "{narrow:?}");
        assert!(narrow[0].ends_with(')'), "{narrow:?}");
        assert!(
            crate::ui::text::display_width(&narrow[0]) <= 46,
            "{narrow:?}"
        );
    }

    #[test]
    fn a_nested_explore_section_header_keeps_the_plain_layout() {
        let mut rows = vec![call("exec", json!({"command": "cargo test"}), Some("ok"))];
        for path in [
            "result-4.json",
            "result-5.json",
            "result-7.json",
            "result-9.json",
        ] {
            rows.push(call("read", json!({"path": path}), Some("ok")));
        }
        assert!(
            drawn(&rows, Detail::Expanded, 160)
                .iter()
                .any(|line| line.contains("Explored 4 files")),
            "the nested explore header names the section"
        );
        let wide = drawn(&rows, Detail::Expanded, 160);
        assert!(
            !wide.iter().any(|line| line.contains("(result-4.json")),
            "the nested section header carries no file names: {wide:?}"
        );
        let narrow = drawn(&rows, Detail::Expanded, 40);
        assert!(
            !narrow.iter().any(|line| line.contains(" more")),
            "a section header after the first line keeps the plain layout: {narrow:?}"
        );
    }

    #[test]
    fn a_call_waiting_on_approval_keeps_its_group_running() {
        let mut parked = call("bash", json!({ "command": "rm x" }), None);
        parked.pending = true;
        parked.parked = true;
        let Block::ToolGroup(group) = project_row(&shared(&[parked]), 0, Detail::Collapsed, None)
        else {
            panic!("not a group");
        };
        assert_eq!(group.state, State::Running);
    }

    #[test]
    fn a_multi_line_script_counts_as_a_command() {
        let rows = [call(
            "exec",
            json!({ "command": "ls\nnpm test" }),
            Some("PASS"),
        )];
        assert_eq!(
            drawn(&rows, Detail::Expanded, 80),
            ["✓ Ran 1 command", "  $ ls", "  npm test", "    PASS"]
        );
    }

    #[test]
    fn a_long_command_is_shown_whole() {
        let body: Vec<String> = (1..=40).map(|i| format!("row {i}")).collect();
        let command = format!("cat > gen.txt <<'EOF'\n{}\nEOF", body.join("\n"));
        let rows = [call("exec", json!({ "command": command }), Some(""))];
        let lines = drawn(&rows, Detail::Expanded, 80);
        assert_eq!(lines.len(), 1 + 42);
        assert_eq!(lines[1], "  $ cat > gen.txt <<'EOF'");
        assert_eq!(lines[42], "  EOF");
    }

    #[test]
    fn summaries_show_each_call_in_order_without_bodies_or_wrapping() {
        let mut failed = call(
            "execute",
            json!({"command": format!("CARGO_TARGET_DIR=/tmp/check cargo clippy {}", "--locked ".repeat(25))}),
            Some("compiler output must stay hidden"),
        );
        failed.result_is_error = true;
        failed.exit_code = Some(101);
        let mut edit = call("edit", json!({"path": "src/main.rs"}), Some("ok"));
        edit.diff =
            Some("@@ -1,1 +1,2 @@\n-secret old body\n+secret new body\n+another line".into());
        let mut waiting = call("wait", json!({"taskId": "task-42"}), None);
        waiting.pending = true;
        let rows = [
            failed,
            call(
                "read",
                json!({"path": "docs/中文/👩‍💻/README.md"}),
                Some("private file body"),
            ),
            call(
                "grep",
                json!({"path": "crates/", "pattern": "BranchLifecycle"}),
                Some("  private match body"),
            ),
            edit,
            call(
                "exec",
                json!({"command": "\npython3 - <<'PY'\nprint('script body')\nPY"}),
                Some("script output"),
            ),
            call(
                "bash",
                json!({"command": "cargo check"}),
                Some("build output"),
            ),
            call(
                "mcp__docs__search",
                json!({"query": "timeline ownership"}),
                Some("web result body"),
            ),
            waiting,
        ];
        let lines = drawn(&rows, Detail::Summary, 200);
        assert_eq!(lines.len(), rows.len() + 1);
        assert!(lines[0].contains("1 failed"), "{lines:?}");
        assert!(
            lines[1].starts_with("  ✗ Execute · CARGO_TARGET_DIR=/tmp/check cargo clippy"),
            "{lines:?}"
        );
        assert_eq!(lines[2], "  ✓ Read · docs/中文/👩‍💻/README.md");
        assert_eq!(lines[3], "  ✓ Grep · crates/ \"BranchLifecycle\"");
        assert_eq!(lines[4], "  ✓ Edited src/main.rs (+2 -1)");
        assert_eq!(lines[5], "  ✓ Exec · python3 - <<'PY' …");
        assert_eq!(lines[6], "  ✓ Bash · cargo check");
        assert_eq!(lines[7], "  ✓ Mcp__docs__search · timeline ownership");
        assert!(lines[8].ends_with("Wait · task-42"), "{lines:?}");
        let text = lines.join("\n");
        for hidden in [
            "compiler output",
            "private file body",
            "private match body",
            "secret old body",
            "secret new body",
            "script body",
            "script output",
            "build output",
            "web result body",
        ] {
            assert!(!text.contains(hidden), "{hidden}: {text}");
        }
        for width in 12..100 {
            let narrow = drawn(&rows, Detail::Summary, width);
            assert_eq!(narrow.len(), rows.len() + 1);
            assert!(
                narrow.iter().all(|line| !line.contains(['▸', '▾'])),
                "{width}: {narrow:?}"
            );
            assert!(
                narrow
                    .iter()
                    .all(|line| crate::ui::text::display_width(line) <= width),
                "{width}: {narrow:?}"
            );
        }
        assert_eq!(drawn(&rows, Detail::Collapsed, 100).len(), 1);
        assert!(
            drawn(&rows, Detail::Expanded, 100)
                .join("\n")
                .contains("print('script body')")
        );
    }

    #[test]
    fn tool_output_cannot_emit_terminal_commands_or_links() {
        let attack = "visible\x1b]52;c;clipboard-payload\x07\x1b]8;;file:///tmp/unsafe-link\x07label\x1b]8;;\x07\x1b[2J";
        let name = "exec";
        let rows = shared(&[call(
            name,
            json!({"command":"echo output", "path":"file.txt"}),
            Some(attack),
        )]);
        let Block::ToolGroup(group) = project_row(&rows, 0, Detail::Expanded, None) else {
            panic!("tool group")
        };
        let theme = Theme::system(ColorMode::TrueColor, Appearance::Dark, None);
        let rendered =
            render_group(&group, 80, &theme.palette, crate::ui::text::RUNNING_MARK).join("\n");
        for control in [
            "\x1b]",
            "\x1b[2J",
            "clipboard-payload",
            "file:///tmp/unsafe-link",
        ] {
            assert!(!rendered.contains(control), "{name}: {rendered:?}");
        }
        assert!(
            crate::sanitize::safe(&rendered).contains("visible"),
            "{name}: {rendered:?}"
        );
    }

    #[test]
    fn a_large_output_shows_only_its_tail() {
        let output: Vec<String> = (1..=100_000).map(|i| format!("line {i}")).collect();
        let rows = [call(
            "exec",
            json!({ "command": "seq" }),
            Some(&output.join("\n")),
        )];
        let lines = drawn(&rows, Detail::Expanded, 80);
        assert_eq!(lines[2], "    … +99985 lines");
        let expected: Vec<String> = (99_986..=100_000)
            .map(|i| format!("    line {i}"))
            .collect();
        assert_eq!(lines[3..], expected);
    }

    #[test]
    fn an_output_that_fits_has_no_more_lines_note() {
        let output: Vec<String> = (1..=15).map(|i| format!("line {i}")).collect();
        let rows = [call(
            "exec",
            json!({ "command": "seq" }),
            Some(&output.join("\n")),
        )];
        let lines = drawn(&rows, Detail::Expanded, 80);
        assert_eq!(lines[2], "    line 1");
        assert_eq!(lines.len(), 17);
    }

    #[test]
    fn hunk_lines_carry_file_numbers_and_dashes_inside_a_hunk_are_content() {
        let mut edit = call("edit", json!({ "path": "a.sql" }), Some("Edited a.sql"));
        edit.diff = Some("@@ -3,2 +3,2 @@\n--- old comment\n+++new value\n same".into());
        let lines = drawn(&[edit], Detail::Expanded, 80);
        assert_eq!(lines[0], "✓ Edited a.sql (+1 -1)");
        assert_eq!(
            lines[1..],
            [
                "  ✓ Edited a.sql +1 -1",
                "    ...",
                "      3 -  -- old comment",
                "      3 +  ++new value",
                "      4    same"
            ]
        );
    }

    #[test]
    fn scrollback_file_results_use_only_recorded_comparisons() {
        let mut overwrite = call(
            "write",
            json!({"path": "config.txt", "content": "proposed body\n"}),
            Some("ok"),
        );
        overwrite.diff = Some(
            "--- config.txt\n+++ config.txt\n@@ -7,2 +7,3 @@\n keep\n-old\n+actual\n+extra\n"
                .into(),
        );
        let lines = drawn(&[overwrite.clone()], Detail::Expanded, 100);
        assert_eq!(lines[0], "✓ Changed config.txt (+2 -1)");
        assert_eq!(lines[1], "  ✓ Write config.txt +2 -1");
        assert!(lines.iter().any(|line| line.contains("8 -  old")));
        assert!(lines.iter().any(|line| line.contains("8 +  actual")));
        assert!(!lines.iter().any(|line| line.contains("proposed body")));

        overwrite.diff =
            Some("--- config.txt\n+++ config.txt\n@@ -7 +7,2 @@\n keep\n+extra\n".into());
        assert_eq!(
            drawn(&[overwrite.clone()], Detail::Expanded, 100)[1],
            "  ✓ Write config.txt +1",
        );
        overwrite.diff = Some("--- /dev/null\n+++ config.txt\n@@ -0,0 +1 @@\n+created\n".into());
        assert_eq!(
            drawn(&[overwrite.clone()], Detail::Expanded, 100)[1],
            "  ✓ Create config.txt +1",
        );
        overwrite.diff = Some("--- config.txt\n+++ config.txt\n".into());
        assert!(
            drawn(&[overwrite.clone()], Detail::Expanded, 100)
                .iter()
                .any(|line| line.contains("No content changes."))
        );

        overwrite.diff =
            Some("--- config.txt\n+++ config.txt\n@@ -1 +1 @@\n-old\n+actual\n".into());
        for name in ["write", "edit"] {
            let mut missing = call(
                name,
                json!({"path": "large.txt", "content": "omitted input\n".repeat(10000),
                    "oldText": "old input", "newText": "new input"}),
                Some("ok"),
            );
            for detail in [Detail::Collapsed, Detail::Summary, Detail::Expanded] {
                let lines = drawn(&[overwrite.clone(), missing.clone()], detail, 100);
                assert!(!lines[0].contains('('), "{lines:?}");
                assert!(
                    !lines.iter().any(|line| line.contains("input")),
                    "{lines:?}"
                );
                if detail == Detail::Expanded {
                    assert!(
                        lines
                            .iter()
                            .any(|line| line.contains("comparison is unavailable"))
                    );
                }
            }
            missing.diff = Some("@@ -1 +1 @@\n-old\n+not applied\n".into());
            missing.pending = true;
            let lines = drawn(&[missing.clone()], Detail::Expanded, 100);
            assert!(!lines[0].contains('('), "{lines:?}");
            assert!(!lines.iter().any(|line| line.contains("not applied")));
            missing.pending = false;
            missing.result_is_error = true;
            let lines = drawn(&[missing], Detail::Expanded, 100);
            assert!(!lines[0].contains('('), "{lines:?}");
            assert!(!lines.iter().any(|line| line.contains("not applied")));
        }
    }

    #[test]
    fn collapsed_edits_name_unique_paths_and_keep_totals_in_mixed_groups() {
        let mut edit = call("edit", json!({ "path": "src/main.rs" }), Some("ok"));
        edit.diff = Some("@@ -1,1 +1,2 @@\n-old\n+new\n+extra".into());
        assert_eq!(
            drawn(&[edit.clone()], Detail::Collapsed, 100),
            ["✓ Edited src/main.rs (+2 -1)"]
        );
        let mut write = call(
            "write",
            json!({ "path": "tests/main.rs", "content": "test\n" }),
            Some("ok"),
        );
        write.diff = Some("--- /dev/null\n+++ tests/main.rs\n@@ -0,0 +1 @@\n+test\n".into());
        let rows = [edit.clone(), edit, write];
        assert_eq!(
            drawn(&rows, Detail::Collapsed, 100),
            ["✓ Changed 2 files (+5 -2) · src/main.rs, tests/main.rs"]
        );
        let mut mixed = vec![call(
            "exec",
            json!({ "command": "cargo check" }),
            Some("ok"),
        )];
        mixed.extend(rows);
        let expected = "✓ Ran 1 command, changed 2 files (+5 -2) · src/main.rs, tests/main.rs";
        assert_eq!(
            drawn(&mixed, Detail::Collapsed, 100),
            [format!("{expected} · cargo")]
        );
        assert_eq!(drawn(&mixed, Detail::Expanded, 100)[0], expected);
        mixed[1].result_is_error = true;
        assert_eq!(
            drawn(&mixed, Detail::Collapsed, 100),
            [
                "✓ Ran 1 command, changed 2 files (+3 -1) · src/main.rs, tests/main.rs · 1 failed · cargo"
            ]
        );
    }

    #[test]
    fn collapsed_edit_paths_fit_the_terminal_without_losing_totals() {
        use crate::ui::i18n::{self, Locale};

        let mut edit = call("edit", json!({ "path": "src/main.rs" }), Some("ok"));
        edit.diff = Some("@@ -1,1 +1,2 @@\n-old\n+new\n+extra".into());
        let mut rows = [
            edit,
            call("edit", json!({ "path": "src/config.rs" }), Some("ok")),
            call("edit", json!({ "path": "tests/config.rs" }), Some("ok")),
        ];
        for row in &mut rows[1..] {
            row.diff = Some(String::new());
        }
        assert_eq!(
            drawn(&rows, Detail::Collapsed, 50),
            ["✓ Edited 3 files (+2 -1) · src/main.rs, … 2 more"]
        );
        assert_eq!(
            drawn(&rows[..1], Detail::Collapsed, 28),
            ["✓ Edited src/main.rs (+2 -1)"]
        );
        let mut unicode = rows[0].clone();
        unicode.tool_input = Some(json!({"path": "src/配置/👩‍💻设置.rs"}));
        for (locale, _, _) in i18n::LOCALES {
            i18n::set(locale);
            for width in 12..100 {
                for scenario in [&rows[..], std::slice::from_ref(&unicode)] {
                    let lines = drawn(scenario, Detail::Collapsed, width);
                    assert_eq!(lines.len(), 1);
                    assert!(!lines[0].contains(['▸', '▾']), "{locale:?}: {lines:?}");
                    assert!(
                        crate::ui::text::display_width(&lines[0]) <= width,
                        "{locale:?}: {lines:?}"
                    );
                    if width >= 60 {
                        assert!(lines[0].contains("(+2 -1)"), "{locale:?}: {lines:?}");
                    }
                }
            }
        }
        i18n::set(Locale::ZhCn);
        assert_eq!(
            drawn(&rows, Detail::Collapsed, 58),
            ["✓ 编辑了 3 个文件 (+2 -1) · src/main.rs，…另 2 个"]
        );
        i18n::set(Locale::En);
    }

    #[test]
    fn a_capped_row_ends_on_a_whole_grapheme_within_the_width() {
        let rows = [call(
            "exec",
            json!({ "command": "printf" }),
            Some(&"😀".repeat(200)),
        )];
        for line in drawn(&rows, Detail::Expanded, 20) {
            assert!(crate::ui::text::display_width(&line) <= 20, "{line}");
        }
    }

    #[test]
    fn a_call_the_run_ended_on_draws_no_empty_error() {
        let rows = [call(
            "edit",
            json!({ "path": "a.ts", "oldText": "x", "newText": "y" }),
            None,
        )];
        assert_eq!(
            drawn(&rows, Detail::Expanded, 80),
            ["✗ Edited a.ts", "  ✗ Edit a.ts"]
        );
    }

    #[test]
    fn an_exec_row_draws_its_command_and_no_boundary() {
        let rows = [call(
            "exec",
            json!({ "command": "cargo test", "sandbox": "host" }),
            Some("ok"),
        )];
        for detail in [Detail::Expanded, Detail::Collapsed] {
            let text = drawn(&rows, detail, 120).join("\n");
            assert!(!text.contains("boundary"), "{text}");
        }
        let expanded = drawn(&rows, Detail::Expanded, 120).join("\n");
        assert!(expanded.contains("cargo test"), "{expanded}");
    }

    #[test]
    fn a_completed_compaction_draws_only_its_summary_body() {
        let dim_agent_types::MessageContent::Text(production) =
            dim_agent_capabilities::history::summary_message("The cache lock moved into a RwLock.")
                .content
        else {
            panic!("summary_message must produce text");
        };
        for text in [
            production.as_str(),
            "The cache lock moved into a RwLock.",
            "<dim-summary>\nThe cache lock moved into a RwLock.\n</dim-summary>",
            "<dim-summary>\nThe cache lock moved into a RwLock.",
            "<dim-summary>\nThe cache lock moved into a RwLock.\n</dim-summary>\n<dim-digest>\nwrote src/cache.rs\n</dim-digest>",
        ] {
            let mut completed = row(RowKind::Compaction, "");
            completed.compaction = Some(CompactionView {
                detail: None,
                state: CompactionState::Completed,
                text: text.into(),
                missing_sections: Vec::new(),
                insufficient: Vec::new(),
            });
            let rows = shared(&[completed]);
            assert_eq!(
                compaction_rows(&rows, Detail::Expanded),
                [
                    "✓ Context compacted",
                    "│ The cache lock moved into a RwLock.",
                ]
            );
            for detail in [Detail::Collapsed, Detail::Summary] {
                assert_eq!(compaction_rows(&rows, detail), ["✓ Context compacted"]);
            }
        }
        let mut fallback = row(RowKind::Compaction, "");
        fallback.compaction = Some(CompactionView {
            detail: None,
            state: CompactionState::completed("fallback"),
            text: "Earlier summary".into(),
            missing_sections: Vec::new(),
            insufficient: Vec::new(),
        });
        let rows = shared(&[fallback]);
        let label = "✓ Context compacted without a new model summary";
        assert_eq!(compaction_rows(&rows, Detail::Collapsed), [label]);
        assert_eq!(
            compaction_rows(&rows, Detail::Expanded),
            [label, "│ Earlier summary"]
        );
        for text in [
            "Keep <dim-summary> literal.",
            "End of recorded background. The live conversation governs.",
            "Background from earlier parts of this session, recorded by a summarizer.",
        ] {
            for (content, expected) in [
                (
                    dim_agent_types::MessageContent::Text(text.into()),
                    text.to_owned(),
                ),
                (
                    dim_agent_types::MessageContent::Text(format!(
                        "<dim-summary>\n{text}\n</dim-summary>"
                    )),
                    text.to_owned(),
                ),
                (
                    dim_agent_capabilities::history::summary_message(text).content,
                    text.replace('<', "&lt;").replace('>', "&gt;"),
                ),
            ] {
                let dim_agent_types::MessageContent::Text(content) = content else {
                    panic!("summary_message must produce text");
                };
                let mut completed = row(RowKind::Compaction, "");
                completed.compaction = Some(CompactionView {
                    detail: None,
                    state: CompactionState::Completed,
                    text: content.into(),
                    missing_sections: Vec::new(),
                    insufficient: Vec::new(),
                });
                let rendered = compaction_rows(&shared(&[completed]), Detail::Expanded);
                let body = rendered[1..]
                    .iter()
                    .map(|line| line.trim_start_matches("│ "))
                    .collect::<Vec<_>>()
                    .join(" ");
                assert_eq!(body, expected);
            }
        }
    }

    fn compaction_rows(rows: &[Arc<ViewRow>], detail: Detail) -> Vec<String> {
        let theme = Theme::system(ColorMode::TrueColor, Appearance::Dark, None);
        let markdown = MarkdownRenderer::new(&theme);
        let block = project_row(rows, 0, detail, None);
        render_block(&block, 60, &theme.palette, &markdown, false)
            .iter()
            .map(|row| {
                let mut out = String::new();
                let mut skip = false;
                for c in row.chars() {
                    match (skip, c) {
                        (false, '\x1b') => skip = true,
                        (true, 'm') => skip = false,
                        (false, c) => out.push(c),
                        _ => {}
                    }
                }
                out
            })
            .collect()
    }
    #[test]
    fn a_program_groups_its_child_calls_without_drawing_the_code() {
        let mut program = call(
            "run_js",
            json!({"code": "const value = await tools.call(\"read\", {path: \"a.rs\"}); return value;"}),
            Some("ok"),
        );
        program.call_id = Some("c1".into());
        program.tool_lookup_done = true;
        let mut child = call("read", json!({"path": "a.rs"}), Some("line"));
        child.call_id = Some("c2".into());
        child.parent_call_id = Some("c1".into());
        let rows = [program, child];
        let collapsed = drawn(&rows, Detail::Collapsed, 80);
        assert_eq!(collapsed, ["✓ Ran code · 1 tool call"]);
        let expanded = drawn(&rows, Detail::Expanded, 80).join("\n");
        assert!(expanded.contains("a.rs"), "{expanded}");
        assert!(!expanded.contains("tools.call"), "{expanded}");
    }

    #[test]
    fn a_program_title_stands_for_the_group_and_keeps_its_child_count() {
        let mut program = call(
            "run_js",
            json!({"code": "return 1", "title": "Read the manifest"}),
            Some("ok"),
        );
        program.call_id = Some("c1".into());
        program.tool_lookup_done = true;
        let mut child = call("read", json!({"path": "Cargo.toml"}), Some("manifest"));
        child.call_id = Some("c2".into());
        child.parent_call_id = Some("c1".into());
        let rows = [program, child];
        assert_eq!(
            drawn(&rows, Detail::Collapsed, 80),
            ["✓ Read the manifest · 1 tool call"]
        );
        assert_eq!(
            drawn(&rows, Detail::Expanded, 80)[0],
            "✓ Read the manifest · 1 tool call"
        );
        assert_eq!(
            drawn_fullscreen(&rows, Detail::Collapsed, 80),
            ["▸ ✓ Read the manifest · 1 tool call"]
        );
        assert_eq!(
            drawn(&rows, Detail::Summary, 80)[0],
            "✓ Read the manifest · 1 tool call",
            "the title replaces the phrase in every detail mode"
        );
    }

    #[test]
    fn a_blank_program_title_keeps_the_phrase_in_the_header_and_the_summary() {
        let mut program = call(
            "run_js",
            json!({"code": "return 1", "title": "   "}),
            Some("ok"),
        );
        program.call_id = Some("c1".into());
        program.tool_lookup_done = true;
        let mut child = call("read", json!({"path": "Cargo.toml"}), Some("manifest"));
        child.call_id = Some("c2".into());
        child.parent_call_id = Some("c1".into());
        let rows = [program, child];
        assert_eq!(
            drawn(&rows, Detail::Collapsed, 80),
            ["✓ Ran code · 1 tool call"]
        );
        assert_eq!(
            drawn(&rows, Detail::Summary, 80)[0],
            "✓ Ran code · 1 tool call"
        );
    }

    #[test]
    fn a_mixed_batch_keeps_its_header_when_a_program_has_a_title() {
        let rows = [
            call("run_js", json!({"code": "return 1"}), Some("ok")),
            call("exec", json!({"command": "cargo check"}), Some("ok")),
        ];
        let mut titled = rows.clone();
        titled[0].tool_input = Some(json!({"code": "return 1", "title": "Read the manifest"}));
        let collapsed = drawn(&rows, Detail::Collapsed, 80);
        assert_eq!(collapsed, ["✓ Ran code, ran 1 command · cargo"]);
        assert_eq!(drawn(&titled, Detail::Collapsed, 80), collapsed);
        for detail in [Detail::Summary, Detail::Expanded] {
            assert_eq!(drawn(&titled, detail, 80)[0], drawn(&rows, detail, 80)[0]);
        }
    }

    fn program(title: &str) -> (ViewRow, ViewRow) {
        let mut program = call(
            "run_js",
            json!({"code": "return 1", "title": title}),
            Some("ok"),
        );
        program.call_id = Some("c1".into());
        program.tool_lookup_done = true;
        let mut child = call("read", json!({"path": "Cargo.toml"}), Some("manifest"));
        child.call_id = Some("c2".into());
        child.parent_call_id = Some("c1".into());
        (program, child)
    }

    #[test]
    fn titles_name_the_rows_of_a_group_with_several_calls() {
        let (program, child) = program("Read the manifest");
        let rows = [
            call(
                "exec",
                json!({"command": "cargo check", "title": "Check the CLI"}),
                Some("ok"),
            ),
            program,
            child,
        ];
        let summary = drawn(&rows, Detail::Summary, 100);
        assert_eq!(
            summary,
            [
                "✓ Ran 1 command, Ran code · 1 tool call",
                "  ✓ Exec · Check the CLI",
                "  ✓ Code · Read the manifest",
                "  ✓ Read · Cargo.toml",
            ]
        );
        let expanded = drawn(&rows, Detail::Expanded, 100);
        assert_eq!(expanded[0], "✓ Ran 1 command, Ran code · 1 tool call");
        for line in [
            "  ✓ Check the CLI",
            "    $ cargo check",
            "  ✓ Read the manifest",
        ] {
            assert!(expanded.iter().any(|row| row == line), "{expanded:?}");
        }
    }

    #[test]
    fn a_fullscreen_program_group_names_itself_once() {
        let (program, child) = program("Read the manifest");
        let lines = drawn_fullscreen(&[program, child], Detail::Expanded, 90);
        assert_eq!(lines[0], "▾ ✓ Read the manifest · 1 tool call");
        assert!(
            !lines.iter().any(|line| line.contains("Ran code")),
            "the program node is the group node, so no phrase row exists: {lines:?}"
        );
        assert_eq!(
            lines
                .iter()
                .filter(|line| line.contains("Read the manifest"))
                .count(),
            1,
            "{lines:?}"
        );
    }

    #[test]
    fn a_fullscreen_program_row_keeps_its_title_beside_another_call() {
        let (program, _) = program("Read the manifest");
        let rows = [
            program,
            call(
                "exec",
                json!({"command": "cargo check", "title": "Check the CLI"}),
                Some("ok"),
            ),
        ];
        let lines = drawn_fullscreen(&rows, Detail::Expanded, 90);
        assert_eq!(lines[0], "▾ ✓ Ran code, ran 1 command");
        for text in ["Read the manifest", "Check the CLI"] {
            assert!(
                lines.iter().any(|line| line.contains(text)),
                "{text} missing: {lines:?}"
            );
        }
    }

    #[test]
    fn a_program_titles_each_child_command() {
        let (program, child) = program("Read the manifest");
        let mut command = call(
            "exec",
            json!({"command": "cargo metadata", "title": "Inspect metadata"}),
            Some("ok"),
        );
        command.call_id = Some("c3".into());
        command.parent_call_id = Some("c1".into());
        let rows = [program, child, command];
        assert_eq!(
            drawn(&rows, Detail::Summary, 100),
            [
                "✓ Read the manifest · 2 tool calls",
                "  ✓ Read · Cargo.toml",
                "  ✓ Exec · Inspect metadata",
            ]
        );
        let expanded = drawn(&rows, Detail::Expanded, 100);
        assert_eq!(expanded[0], "✓ Read the manifest · 2 tool calls");
        for line in ["  ✓ Inspect metadata", "    $ cargo metadata", "      ok"] {
            assert!(expanded.iter().any(|row| row == line), "{expanded:?}");
        }
    }

    #[test]
    fn an_agent_request_names_its_agent_in_every_detail_mode() {
        let mut working = call(
            "agent",
            json!({
                "action": "request",
                "title": "Fix the login bug",
                "profile": {"name": "Reviewer", "description": "Reviews changes"},
                "prompt": "Check the diff"
            }),
            None,
        );
        working.pending = true;
        let rows = [working];

        assert_eq!(
            drawn(&rows, Detail::Collapsed, 100),
            ["· Working with 1 agent"]
        );
        assert_eq!(
            drawn(&rows, Detail::Summary, 100),
            ["· Working with 1 agent", "  · Reviewer · Fix the login bug"]
        );
        assert_eq!(
            drawn(&rows, Detail::Expanded, 100),
            ["· Working with 1 agent", "  · Reviewer · Fix the login bug"]
        );

        let mut done = call(
            "agent",
            json!({
                "action": "request",
                "title": "Fix the login bug",
                "profile": {"name": "Reviewer", "description": "Reviews changes"},
                "prompt": "Check the diff"
            }),
            Some("looks good"),
        );
        done.batch = Some("r2".into());
        let rows = [done];
        assert_eq!(
            drawn(&rows, Detail::Collapsed, 100),
            ["✓ Worked with 1 agent"]
        );
    }

    #[test]
    fn an_agent_request_to_a_known_agent_keeps_the_phrase_and_shows_its_task_title() {
        let mut working = call(
            "agent",
            json!({
                "action": "request",
                "title": "Fix the login bug",
                "agentId": "reviewer",
                "sessionId": "member-b",
                "prompt": "Check the diff"
            }),
            None,
        );
        working.pending = true;
        let rows = [working];
        assert_eq!(
            drawn(&rows, Detail::Summary, 100),
            ["· Working with 1 agent", "  · Agent · Fix the login bug"]
        );
    }

    #[test]
    fn a_read_only_command_keeps_its_explore_row_over_its_title() {
        let rows = [call(
            "exec",
            json!({"command": "cat Cargo.toml", "title": "Inspect the manifest"}),
            Some("[package]"),
        )];
        assert_eq!(
            drawn(&rows, Detail::Collapsed, 80),
            ["✓ Explored 1 file (Cargo.toml) · cat"]
        );
        assert_eq!(
            drawn(&rows, Detail::Summary, 80),
            [
                "✓ Explored 1 file (Cargo.toml)",
                "  ✓ Exec · cat Cargo.toml"
            ]
        );
    }
}
