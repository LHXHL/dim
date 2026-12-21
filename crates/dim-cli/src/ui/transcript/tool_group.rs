use std::collections::HashMap;

use serde_json::Value;
use unicode_segmentation::UnicodeSegmentation;

use crate::model::view::{
    MemberCard, MemberConversationState, MemberTarget, RowKind, TaskKind, ToolReviewBadge, ViewRow,
};
use crate::ui::i18n::{t, tf};
use crate::ui::text::{DONE_MARK, FAILED_MARK, RUNNING_MARK, SHELL_MARK, display_width};
use crate::ui::theme::Palette;
use crate::ui::theme::ansi::{Paint, fg, paint};

const DIFF_MAX_LINES: usize = 40;
const LINE_NUMBER_MIN_WIDTH: usize = 3;
const WRAP_MAX_ROWS: usize = 4;
const TAIL_MAX_ROWS: usize = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Detail {
    Collapsed,
    Summary,
    Expanded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Running,
    Done,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tone {
    Text,
    Muted,
    Success,
    Danger,
    DiffAdd,
    DiffRemove,
    Path,
    Program,
    Flag,
    Quoted,
    Operator,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Span {
    text: String,
    tone: Tone,
}

fn span(text: impl Into<String>, tone: Tone) -> Span {
    let text = text.into();
    Span {
        text: match crate::ui::text::expand_tabs(&text) {
            std::borrow::Cow::Borrowed(_) => text,
            std::borrow::Cow::Owned(expanded) => expanded,
        },
        tone,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mark {
    Running,
    Done,
    Failed,
    DoneMuted,
    FailedMuted,
    Command,
    CommandFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Overflow {
    Truncate,
    Wrap,
    Rows(usize),
    Whole,
    Tail,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Line {
    indent: usize,
    mark: Option<Mark>,
    spans: Vec<Span>,
    overflow: Overflow,
    hang: usize,
    action: Option<String>,
    disclosure: Option<(String, bool)>,
    body_of: Option<String>,
}

fn header_line(indent: usize, mark: Mark, spans: Vec<Span>) -> Line {
    Line {
        indent,
        mark: Some(mark),
        spans,
        overflow: Overflow::Truncate,
        hang: 0,
        action: None,
        disclosure: None,
        body_of: None,
    }
}

fn body_line(indent: usize, text: impl Into<String>, tone: Tone, overflow: Overflow) -> Line {
    Line {
        indent,
        mark: None,
        spans: vec![span(text, tone)],
        overflow,
        hang: 0,
        action: None,
        disclosure: None,
        body_of: None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolGroup {
    pub state: State,
    pub detail: Detail,
    pub id: String,
    interactive: bool,
    pub cards: Vec<String>,
    pub(crate) source: String,
    pub(crate) awaiting_origins: bool,
    pub(crate) known_origins: usize,
    collapsed: Vec<Line>,
    summary: Vec<Line>,
    expanded: Vec<Line>,
}

impl ToolGroup {
    pub(crate) fn is_open(&self, node: &str) -> bool {
        self.lines().iter().any(|line| {
            line.disclosure
                .as_ref()
                .is_some_and(|(id, open)| id == node && *open)
        })
    }

    fn lines(&self) -> &[Line] {
        if self.interactive {
            return &self.expanded;
        }
        match self.detail {
            Detail::Collapsed => &self.collapsed,
            Detail::Summary => &self.summary,
            Detail::Expanded => &self.expanded,
        }
    }
}

impl Detail {
    pub fn label(self) -> &'static str {
        match self {
            Self::Collapsed => "collapsed",
            Self::Summary => "summary",
            Self::Expanded => "expanded",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Collapsed => Self::Summary,
            Self::Summary => Self::Expanded,
            Self::Expanded => Self::Collapsed,
        }
    }

    pub fn flipped(self) -> Self {
        match self {
            Detail::Collapsed => Detail::Expanded,
            Detail::Summary | Detail::Expanded => Detail::Collapsed,
        }
    }
}

struct Call<'a> {
    name: String,
    input: Option<&'a Value>,
    parent: Option<&'a str>,
    state: State,
    result: Option<&'a str>,
    diff: Option<&'a str>,
    exit_code: Option<i64>,
    member: Option<&'a MemberCard>,
    review: Option<ToolReviewBadge>,
}

impl<'a> Call<'a> {
    fn of(row: &'a ViewRow) -> Self {
        let state = if row.pending {
            State::Running
        } else if row.result_is_error || row.result_text.is_none() {
            State::Failed
        } else {
            State::Done
        };
        Self {
            name: row.tool_name.as_deref().unwrap_or("tool").to_lowercase(),
            input: row.tool_input.as_ref(),
            parent: row.parent_call_id.as_deref(),
            state,
            result: row.result_text.as_deref(),
            diff: row.diff.as_deref(),
            exit_code: row.exit_code,
            member: row.member.as_deref(),
            review: row.review,
        }
    }

    fn string(&self, key: &str) -> Option<&'a str> {
        self.input?.get(key)?.as_str().filter(|s| !s.is_empty())
    }

    fn title(&self) -> Option<String> {
        let title = first_line(self.string("title"));
        let title = title.trim();
        (!title.is_empty()).then(|| title.to_owned())
    }

    fn agent_name(&self) -> Option<String> {
        let name = first_line(self.input?.get("profile")?.get("name")?.as_str());
        let name = name.trim();
        (!name.is_empty()).then(|| name.to_owned())
    }

    fn path(&self) -> &'a str {
        self.string("path")
            .or_else(|| self.string("file_path"))
            .unwrap_or("")
    }

    fn background(&self) -> bool {
        self.input
            .and_then(|i| i.get("runInBackground"))
            .and_then(Value::as_bool)
            == Some(true)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExploreKind {
    File,
    Page,
    Skill,
    Search,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Program,
    Explore,
    Command,
    Edit,
    Check,
    Agent,
    Tool,
}

enum Item<'a> {
    Program {
        call: Call<'a>,
    },
    Explore {
        call: Call<'a>,
        kind: ExploreKind,
        label: &'static str,
        detail: String,
    },
    Command {
        call: Call<'a>,
        command: String,
    },
    Edit {
        call: Call<'a>,
        write: bool,
    },
    Check {
        call: Call<'a>,
    },
    Agent {
        call: Call<'a>,
        detail: String,
    },
    Tool {
        call: Call<'a>,
    },
}

impl<'a> Item<'a> {
    fn call(&self) -> &Call<'a> {
        match self {
            Item::Program { call }
            | Item::Explore { call, .. }
            | Item::Command { call, .. }
            | Item::Edit { call, .. }
            | Item::Check { call }
            | Item::Agent { call, .. }
            | Item::Tool { call } => call,
        }
    }

    fn section(&self) -> Section {
        match self {
            Item::Program { .. } => Section::Program,
            Item::Explore { .. } => Section::Explore,
            Item::Command { .. } => Section::Command,
            Item::Edit { .. } => Section::Edit,
            Item::Check { .. } => Section::Check,
            Item::Agent { .. } => Section::Agent,
            Item::Tool { .. } => Section::Tool,
        }
    }

    fn explore_kind(&self) -> Option<ExploreKind> {
        match self {
            Item::Explore { kind, .. } => Some(*kind),
            _ => None,
        }
    }

    fn rejected(&self) -> bool {
        self.call().member.is_some_and(rejected)
    }
}

fn rejected(card: &MemberCard) -> bool {
    card.task.finished.is_some() && card.task.kind == TaskKind::Member(MemberTarget::Starting)
}

pub fn project_group(rows: &[&ViewRow], detail: Detail) -> ToolGroup {
    project(rows, detail, None, false)
}

pub fn group_id(row: &ViewRow) -> String {
    format!("group:{}", row.batch.as_deref().unwrap_or(&row.row_id))
}

pub fn project_fullscreen_group(
    rows: &[&ViewRow],
    detail: Detail,
    choices: Option<&HashMap<String, bool>>,
) -> ToolGroup {
    project(rows, detail, choices, true)
}

fn project(
    rows: &[&ViewRow],
    detail: Detail,
    choices: Option<&HashMap<String, bool>>,
    interactive: bool,
) -> ToolGroup {
    let items: Vec<Item<'_>> = rows.iter().map(|row| classify(Call::of(row))).collect();
    let states: Vec<State> = items.iter().map(|item| item.call().state).collect();
    let state = group_state(&states);
    let mark = state_mark(state);
    let roots: Vec<&Item<'_>> = items
        .iter()
        .filter(|item| item.call().parent.is_none())
        .collect();
    let children: Vec<&Item<'_>> = items
        .iter()
        .filter(|item| item.call().parent.is_some())
        .collect();
    let sections = ordered_sections(&roots);
    let mut header = header_spans(&roots, &sections);
    if let Some(first) = header.first_mut() {
        first.text = capitalize(&first.text);
    }
    if !children.is_empty() {
        let calls = counted(children.len(), TOOL_CALL);
        header.push(span(format!(" · {calls}"), Tone::Muted));
    }
    let started = items.iter().filter(|item| !item.rejected()).count();
    let failed = items
        .iter()
        .filter(|item| !item.rejected() && item.call().state == State::Failed)
        .count();
    if failed > 0 && failed < started {
        header.push(span(
            tf(" · {count} failed", &[("count", &failed.to_string())]),
            Tone::Danger,
        ));
    }
    let label = single_label(&roots, &children);

    let id = group_id(rows[0]);
    let cards = items
        .iter()
        .filter_map(|item| Some(item.call().member?.task.id.clone()))
        .collect();
    let source = rows[0].row_id.clone();
    let known_origins = rows
        .iter()
        .filter(|row| row.tool_lookup_done || row.tool_name.is_some() && row.tool_input.is_some())
        .count();
    let awaiting_origins = rows.iter().any(|row| {
        !row.pending
            && !row.tool_lookup_done
            && (row.tool_name.is_none() || row.tool_input.is_none())
    });
    if interactive {
        let open = choices
            .and_then(|choices| choices.get(&id).copied())
            .unwrap_or(detail != Detail::Collapsed);
        let mut body = Vec::new();
        let single_program = roots.len() == 1 && roots[0].section() == Section::Program;
        let parent = single_program
            .then(|| {
                rows.iter()
                    .find(|row| row.parent_call_id.is_none())
                    .and_then(|row| row.call_id.as_deref())
            })
            .flatten();
        append_interactive(
            &mut body,
            &Interactive {
                items: &items,
                rows,
                detail,
                choices,
                headline: label.as_deref(),
            },
            parent,
            &id,
            2,
        );
        if single_program && children.is_empty() && state == State::Running {
            let mut line = body_line(4, t("Waiting for result…"), Tone::Muted, Overflow::Wrap);
            line.body_of = Some(id.clone());
            body.push(line);
        } else if single_program && state == State::Failed {
            let before = body.len();
            append_error(&mut body, roots[0].call(), 4);
            for line in &mut body[before..] {
                line.body_of = Some(id.clone());
            }
        }
        let header = match &label {
            Some(label) => labelled_header(label, &header),
            None => header,
        };
        let mut first = header_line(0, mark, header);
        first.disclosure = (!body.is_empty()).then_some((id.clone(), open));
        let mut expanded = vec![first];
        if open {
            expanded.extend(body);
        }
        return ToolGroup {
            state,
            detail,
            id,
            interactive,
            cards,
            source,
            known_origins,
            awaiting_origins,
            collapsed: Vec::new(),
            summary: Vec::new(),
            expanded,
        };
    }

    let headline = label.as_deref();
    let mut expanded_header = header.clone();
    if let Some(label) = &label {
        expanded_header = labelled_header(label, &header);
    }
    let mut expanded = vec![header_line(0, mark, expanded_header.clone())];
    for run in section_runs(&roots) {
        append_section(
            &mut expanded,
            run[0].section(),
            &run,
            roots.len() > 1,
            headline,
        );
    }
    for run in section_runs(&children) {
        append_section(&mut expanded, run[0].section(), &run, true, headline);
    }

    let mut summary_header = header.clone();
    if let Some(label) = &label {
        summary_header = labelled_header(label, &header);
    }
    let mut summary = vec![header_line(0, mark, summary_header)];
    for item in roots.iter().chain(children.iter()) {
        append_summary(&mut summary, item, headline);
    }

    let mut programs: Vec<(String, usize)> = Vec::new();
    for item in &roots {
        let call = item.call();
        if matches!(call.name.as_str(), "exec" | "execute" | "bash")
            && let Some(program) = call.string("command").and_then(command_program)
        {
            if let Some((_, count)) = programs.iter_mut().find(|(name, _)| *name == program) {
                *count += 1;
            } else {
                programs.push((program, 1));
            }
        }
    }
    let mut collapsed_header = expanded_header;
    if label.is_some() {
        if let Some((program, _)) = programs.first() {
            collapsed_header.push(span(format!(" · {program}"), Tone::Muted));
        }
    } else if !programs.is_empty() {
        let names = programs
            .into_iter()
            .map(|(name, count)| {
                if count == 1 {
                    name
                } else {
                    format!("{name} ×{count}")
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        collapsed_header.push(span(format!(" · {names}"), Tone::Muted));
    }
    let mut collapsed = vec![header_line(0, mark, collapsed_header)];
    let now = now_ms();
    for item in &items {
        if let Item::Agent { call, .. } = item
            && call.member.is_some()
        {
            append_card(&mut collapsed, call, now, Detail::Collapsed);
        }
    }
    ToolGroup {
        state,
        detail,
        id,
        interactive,
        cards,
        source,
        known_origins,
        awaiting_origins,
        collapsed,
        summary,
        expanded,
    }
}

struct Interactive<'a> {
    items: &'a [Item<'a>],
    rows: &'a [&'a ViewRow],
    detail: Detail,
    choices: Option<&'a HashMap<String, bool>>,
    headline: Option<&'a str>,
}

fn append_interactive(
    lines: &mut Vec<Line>,
    ctx: &Interactive<'_>,
    parent: Option<&str>,
    owner: &str,
    indent: usize,
) {
    let Interactive {
        items,
        rows,
        detail,
        choices,
        headline,
    } = *ctx;
    for (item, row) in items.iter().zip(rows) {
        let belongs = match parent {
            Some(parent) => item.call().parent == Some(parent),
            None => item.call().parent.is_none_or(|parent| {
                !rows
                    .iter()
                    .any(|row| row.call_id.as_deref() == Some(parent))
            }),
        };
        if !belongs {
            continue;
        }
        let call = item.call();
        let children = row.call_id.as_deref().map_or(0, |id| {
            items
                .iter()
                .filter(|item| item.call().parent == Some(id))
                .count()
        });
        let mut content = Vec::new();
        match item {
            Item::Edit { write, .. } => {
                let diff = if call.state == State::Done {
                    call.diff.map(read_diff_lines).unwrap_or_default()
                } else {
                    Vec::new()
                };
                let label = if !write {
                    "Edit"
                } else if call
                    .diff
                    .is_some_and(|diff| diff.starts_with("--- /dev/null\n"))
                {
                    "Create"
                } else {
                    "Write"
                };
                let mut spans = vec![
                    span(format!("{} ", t(label)), Tone::Text),
                    span(call.path(), Tone::Path),
                ];
                let (added, removed) = diff_counts(&diff);
                if added > 0 {
                    spans.push(span(format!(" +{added}"), Tone::Success));
                }
                if removed > 0 {
                    spans.push(span(format!(" −{removed}"), Tone::Danger));
                }
                content.push(header_line(2, state_mark(call.state), spans));
                if call.state == State::Failed {
                    append_error(&mut content, call, 4);
                } else if call.state == State::Done {
                    if call.diff.is_none() {
                        content.push(body_line(
                            4,
                            t("Before/after comparison is unavailable for this record."),
                            Tone::Muted,
                            Overflow::Wrap,
                        ));
                    } else if diff.is_empty() {
                        content.push(body_line(
                            4,
                            t("No content changes."),
                            Tone::Muted,
                            Overflow::Wrap,
                        ));
                    } else {
                        append_diff(&mut content, &diff, true);
                    }
                }
            }
            Item::Command { command, .. } => {
                if let Some(label) = row_label(item, headline) {
                    content.push(header_line(
                        2,
                        state_mark(call.state),
                        vec![span(label, Tone::Text)],
                    ));
                }
                let at = content.len();
                append_command(&mut content, call, &first_line(Some(command)), 2);
                if let Some(header) = content.get_mut(at) {
                    header.overflow = Overflow::Truncate;
                }
                if command.lines().count() > 1 {
                    content.insert(at + 1, body_line(4, command, Tone::Text, Overflow::Rows(8)));
                }
                if call.state == State::Running {
                    let output = output_lines(call.result);
                    if !output.is_empty() {
                        content.push(body_line(4, output.join("\n"), Tone::Muted, Overflow::Tail));
                    } else {
                        content.push(body_line(
                            4,
                            t("Waiting for result…"),
                            Tone::Muted,
                            Overflow::Wrap,
                        ));
                    }
                }
            }
            Item::Agent { .. } if call.member.is_some() => {
                append_card(&mut content, call, now_ms(), Detail::Expanded);
                let last = content.len().saturating_sub(1);
                for (at, line) in content.iter_mut().enumerate() {
                    if at != last {
                        line.action = None;
                    }
                }
            }
            _ => {
                if matches!(item, Item::Program { .. }) {
                    let mut spans = match row_label(item, headline) {
                        Some(label) => vec![span(label, Tone::Text)],
                        None => phrase(PhraseKey::Program, &[item]),
                    };
                    if children > 0 {
                        spans.push(span(
                            format!(" · {}", counted(children, TOOL_CALL)),
                            Tone::Muted,
                        ));
                    }
                    content.push(header_line(2, state_mark(call.state), spans));
                } else {
                    append_summary(&mut content, item, headline);
                }
                if let Some(header) = content.first_mut() {
                    header.action = None;
                    if let Item::Explore { label, detail, .. } = item {
                        match call.name.as_str() {
                            "read" => {
                                header.spans = vec![
                                    span(format!("{} ", t(label)), Tone::Text),
                                    span(call.path(), Tone::Path),
                                ];
                                if let Some(offset) = call
                                    .input
                                    .and_then(|input| input.get("offset"))
                                    .and_then(Value::as_u64)
                                {
                                    header
                                        .spans
                                        .push(span(format!(" · L{offset}"), Tone::Muted));
                                }
                            }
                            "grep" | "glob" => {
                                header.spans = vec![
                                    span(format!("{} ", t(label)), Tone::Text),
                                    span(
                                        quote(
                                            call.string("pattern")
                                                .or_else(|| call.string("query"))
                                                .unwrap_or(""),
                                        ),
                                        Tone::Text,
                                    ),
                                    span(format!(" {}", call.path()), Tone::Path),
                                ];
                            }
                            _ => {
                                header.spans = vec![
                                    span(format!("{} ", t(label)), Tone::Text),
                                    span(detail, Tone::Text),
                                ];
                            }
                        }
                    }
                }
                if !matches!(item, Item::Program { .. }) {
                    if matches!(item, Item::Tool { .. })
                        && let Some(input) = call.input
                    {
                        content.push(body_line(
                            4,
                            format!(
                                "{}\n{}",
                                t("Input"),
                                serde_json::to_string_pretty(input).unwrap()
                            ),
                            Tone::Muted,
                            Overflow::Rows(8),
                        ));
                    }
                    let output = output_lines(call.result);
                    if !output.is_empty() {
                        if matches!(item, Item::Tool { .. }) {
                            content.push(body_line(
                                4,
                                t("Result"),
                                Tone::Muted,
                                Overflow::Truncate,
                            ));
                        }
                        content.push(body_line(
                            4,
                            output.join("\n"),
                            if call.state == State::Failed {
                                Tone::Danger
                            } else {
                                Tone::Text
                            },
                            Overflow::Tail,
                        ));
                    } else if call.state == State::Running {
                        content.push(body_line(
                            4,
                            t("Waiting for result…"),
                            Tone::Muted,
                            Overflow::Wrap,
                        ));
                    }
                } else if call.state == State::Failed {
                    append_error(&mut content, call, 4);
                }
            }
        }
        if content.len() == 1 && call.state == State::Running && children == 0 {
            content.push(body_line(
                4,
                t("Waiting for result…"),
                Tone::Muted,
                Overflow::Wrap,
            ));
        }
        let foldable = content.len() > 1
            || children > 0
            || !row.pending
                && !row.tool_lookup_done
                && (row.tool_name.is_none() || row.tool_input.is_none());
        let id = format!("call:{}", row.row_id);
        let open = choices
            .and_then(|choices| choices.get(&id).copied())
            .unwrap_or(if children > 0 {
                detail != Detail::Collapsed
            } else {
                detail == Detail::Expanded
            });
        let mut header = content.remove(0);
        header.indent = indent;
        if foldable {
            header.disclosure = Some((id.clone(), open));
        } else if header.action.is_none() {
            header.body_of = Some(owner.to_owned());
        }
        if call.state == State::Running {
            let label = match call.review {
                Some(ToolReviewBadge::Reviewing { started_at_ms })
                    if now_ms().saturating_sub(started_at_ms) >= 200 =>
                {
                    t("Reviewing…")
                }
                _ => t("Running…"),
            };
            header.spans.push(span(format!(" · {label}"), Tone::Muted));
        } else if let Some(badge) = call.review {
            match badge {
                ToolReviewBadge::AutoApproved => {
                    header
                        .spans
                        .push(span(format!(" · {}", t("auto-approved")), Tone::Muted));
                }
                ToolReviewBadge::AutoDenied => {
                    header
                        .spans
                        .push(span(format!(" · {}", t("auto-denied")), Tone::Muted));
                }
                ToolReviewBadge::Reviewing { .. } => {}
            }
        }
        lines.push(header);
        if !foldable || !open {
            continue;
        }
        for mut line in content {
            line.indent += indent;
            if line.action.is_none() {
                line.body_of = Some(id.clone());
            }
            lines.push(line);
        }
        if children > 0 {
            append_interactive(lines, ctx, row.call_id.as_deref(), &id, indent + 2);
        }
    }
}

fn append_summary(lines: &mut Vec<Line>, item: &Item<'_>, headline: Option<&str>) {
    let call = item.call();
    let label = row_label(item, headline);
    if matches!(item, Item::Program { .. }) && label.is_none() {
        return;
    }
    let mut spans = match item {
        Item::Edit { .. } => edit_header(&[item]),
        Item::Agent { detail, .. } => {
            let (lead, detail) = agent_row(call, detail);
            let mut spans = vec![span(lead, Tone::Text)];
            if !detail.is_empty() {
                spans.push(span(
                    format!(" · {}", first_line(Some(&detail))),
                    Tone::Muted,
                ));
            }
            spans
        }
        _ => {
            let detail = label.unwrap_or_else(|| summary_detail(item));
            let mut spans = vec![span(normalize(&call.name), Tone::Text)];
            if !detail.is_empty() {
                spans.push(span(
                    format!(" · {}", first_line(Some(&detail))),
                    Tone::Muted,
                ));
            }
            spans
        }
    };
    if let Some(first) = spans.first_mut() {
        first.text = capitalize(&first.text);
    }
    let mut line = header_line(2, state_mark(call.state), spans);
    line.action = call.member.and_then(|card| {
        matches!(card.task.kind, TaskKind::Member(MemberTarget::Session(_)))
            .then(|| card.task.id.clone())
    });
    lines.push(line);
}

fn summary_detail(item: &Item<'_>) -> String {
    let call = item.call();
    match call.name.as_str() {
        "exec" | "execute" | "bash" => {
            let command = normalize(call.string("command").unwrap_or(""));
            let mut preview = first_line(Some(&command));
            if command.trim().lines().count() > 1 {
                preview.push_str(" …");
            }
            preview
        }
        "read" => call.path().to_owned(),
        "grep" => [
            call.path().to_owned(),
            quote(
                call.string("pattern")
                    .or_else(|| call.string("query"))
                    .unwrap_or(""),
            ),
        ]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" "),
        _ => summarize_input(call.input),
    }
}

fn classify(call: Call<'_>) -> Item<'_> {
    let explore = |call, kind, label, detail| Item::Explore {
        call,
        kind,
        label,
        detail,
    };
    match call.name.as_str() {
        "codemode" => Item::Program { call },
        "read" => {
            let detail = base_name(call.path()).to_owned();
            explore(call, ExploreKind::File, "Read", detail)
        }
        "glob" => {
            let mut parts = vec![call.string("pattern").unwrap_or("").to_owned()];
            if call.state == State::Done {
                parts.extend(glob_files(call.result).map(str::to_owned));
            }
            explore(call, ExploreKind::Search, "List", parts.join(" "))
        }
        "grep" => {
            let pattern = call
                .string("pattern")
                .or_else(|| call.string("query"))
                .unwrap_or("");
            let first_match = if call.state == State::Done {
                grep_matches(call.result).next().unwrap_or("")
            } else {
                ""
            };
            let detail = [call.path(), &quote(pattern), first_match]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            explore(call, ExploreKind::Search, "Grep", detail)
        }
        "websearch" | "web_search" => {
            let detail = format!("· {}", call.string("query").unwrap_or(""));
            explore(call, ExploreKind::Search, "Search the web", detail)
        }
        "webfetch" | "web_fetch" => {
            let detail = call.string("url").unwrap_or("").to_owned();
            explore(call, ExploreKind::Page, "Read", detail)
        }
        "skill" => {
            let detail = call.string("skill_name").unwrap_or("").to_owned();
            explore(call, ExploreKind::Skill, "Read skill", detail)
        }
        "exec" | "execute" | "bash" => {
            let command = call.string("command").unwrap_or("").to_owned();
            let output = call.exit_code.filter(|code| *code != 0).and_then(|code| {
                let note = format!("Command exited with code {code}.");
                call.result
                    .map(|text| text.trim_suffix(note.as_str()).trim_end())
            });
            let read_only = if call.background() {
                None
            } else {
                explore_command(&command, output.or(call.result))
            };
            match read_only {
                Some((kind, label, detail)) => {
                    let mut call = call;
                    if output.is_some() {
                        call.state = State::Done;
                        call.result = output;
                    }
                    explore(call, kind, label, detail)
                }
                None => Item::Command { call, command },
            }
        }
        "wait" => Item::Check { call },
        "agent" => {
            let action = call.string("action").unwrap_or("");
            let detail = match action {
                "request" => call.string("prompt"),
                "message" => call.string("content"),
                _ => call.string("agentId"),
            }
            .map_or_else(
                || action.to_owned(),
                |text| {
                    let first = text.lines().next().unwrap_or("");
                    if action.is_empty() {
                        first.to_owned()
                    } else {
                        format!("{action} · {first}")
                    }
                },
            );
            Item::Agent { call, detail }
        }
        "edit" => Item::Edit { call, write: false },
        "write" => Item::Edit { call, write: true },
        _ => Item::Tool { call },
    }
}

fn explore_command(
    command: &str,
    result: Option<&str>,
) -> Option<(ExploreKind, &'static str, String)> {
    if command.contains(['|', '&', ';', '<', '>', '`', '$', '(', ')', '{', '}', '\n']) {
        return None;
    }
    let program = command.split_whitespace().next().unwrap_or("");
    let args = command_args(command);
    match program {
        "ls" | "tree" | "find" | "fd" => {
            let listed = output_lines(result);
            let detail = args
                .iter()
                .copied()
                .chain(listed.iter().map(String::as_str).filter(|l| !l.is_empty()))
                .collect::<Vec<_>>()
                .join(" ");
            Some((ExploreKind::Search, "List", detail))
        }
        "cat" | "head" | "tail" | "wc" | "stat" | "file" => {
            let names = args.iter().map(|a| base_name(a)).collect::<Vec<_>>();
            let detail = if names.is_empty() {
                ".".to_owned()
            } else {
                names.join(" ")
            };
            Some((ExploreKind::File, "Read", detail))
        }
        "rg" | "grep" => Some((ExploreKind::Search, "Grep", args.join(" "))),
        "git" if matches!(args.first(), Some(&("log" | "show" | "blame"))) => Some((
            ExploreKind::Search,
            "Search git history",
            first_line(result),
        )),
        _ => None,
    }
}

fn command_args(command: &str) -> Vec<&str> {
    let mut words = command.split_whitespace();
    let program = words.next().unwrap_or("");
    let value_flags: &[&str] = match program {
        "head" | "tail" => &["-n", "-c", "--lines", "--bytes"],
        _ => &[],
    };
    let mut args = Vec::new();
    let mut skip_value = false;
    for word in words {
        if skip_value {
            skip_value = false;
            continue;
        }
        if word.starts_with('-') {
            skip_value = value_flags.contains(&word);
            continue;
        }
        args.push(word);
    }
    args
}

fn header_spans(items: &[&Item<'_>], sections: &[Section]) -> Vec<Span> {
    if let [section] = sections {
        return match section {
            Section::Explore => explore_header(items),
            _ => phrase(phrase_key(items[0]), items),
        };
    }
    let mut keys: Vec<PhraseKey> = Vec::new();
    for item in items {
        let key = phrase_key(item);
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    let mut spans = Vec::new();
    for key in keys {
        if !spans.is_empty() {
            spans.push(span(t(", "), Tone::Text));
        }
        let members: Vec<&Item<'_>> = items
            .iter()
            .copied()
            .filter(|item| phrase_key(item) == key)
            .collect();
        spans.extend(phrase(key, &members));
    }
    spans
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PhraseKey {
    Program,
    Search,
    Explore,
    Skill,
    Command,
    Edit,
    Check,
    Agent,
    Tool,
}

fn phrase_key(item: &Item<'_>) -> PhraseKey {
    match item {
        Item::Program { .. } => PhraseKey::Program,
        Item::Explore { kind, .. } => match kind {
            ExploreKind::Search => PhraseKey::Search,
            ExploreKind::Skill => PhraseKey::Skill,
            ExploreKind::File | ExploreKind::Page => PhraseKey::Explore,
        },
        Item::Command { .. } => PhraseKey::Command,
        Item::Edit { .. } => PhraseKey::Edit,
        Item::Check { .. } => PhraseKey::Check,
        Item::Agent { .. } => PhraseKey::Agent,
        Item::Tool { .. } => PhraseKey::Tool,
    }
}

fn running(members: &[&Item<'_>]) -> bool {
    members
        .iter()
        .any(|item| item.call().state == State::Running)
}

fn phrase(key: PhraseKey, members: &[&Item<'_>]) -> Vec<Span> {
    let verb = |past: &'static str, progressive: &'static str| {
        t(if running(members) { progressive } else { past })
    };
    let n = members.len();
    let text = match key {
        PhraseKey::Program => t(if running(members) {
            "Running code"
        } else {
            "Ran code"
        })
        .to_owned(),
        PhraseKey::Search => format!("{} {}", verb("ran", "running"), counted(n, SEARCH)),
        PhraseKey::Skill => format!("{} {}", verb("read", "reading"), counted(n, SKILL)),
        PhraseKey::Explore => {
            let files = explore_file_count(members);
            let pages = members
                .iter()
                .filter(|item| item.explore_kind() == Some(ExploreKind::Page))
                .count();
            let items = match (files, pages) {
                (0, pages) => counted(pages, WEB_PAGE),
                (files, 0) => counted(files, FILE),
                (files, pages) => tf(
                    "{files} and {pages}",
                    &[
                        ("files", &counted(files, FILE)),
                        ("pages", &counted(pages, WEB_PAGE)),
                    ],
                ),
            };
            let verb = if pages == 0 {
                verb("read", "reading")
            } else {
                verb("explored", "exploring")
            };
            format!("{verb} {items}")
        }
        PhraseKey::Command => format!("{} {}", verb("ran", "running"), counted(n, COMMAND)),
        PhraseKey::Edit => return edit_header(members),
        PhraseKey::Check => format!("{} {}", verb("checked on", "checking on"), counted(n, TASK)),
        PhraseKey::Agent => {
            let rejected = members.iter().filter(|item| item.rejected()).count();
            let started = n - rejected;
            if started == 0 {
                counted(rejected, DELEGATION)
            } else {
                let mut phrase = format!(
                    "{} {}",
                    verb("worked with", "working with"),
                    counted(started, AGENT)
                );
                if rejected > 0 {
                    phrase.push_str(&tf(
                        " · {count} rejected",
                        &[("count", &rejected.to_string())],
                    ));
                }
                phrase
            }
        }
        PhraseKey::Tool => format!("{} {}", verb("ran", "running"), counted(n, TOOL)),
    };
    vec![span(text, Tone::Text)]
}

fn explore_file_paths(members: &[&Item<'_>]) -> Vec<String> {
    let mut paths: Vec<String> = Vec::new();
    for item in members {
        if item.explore_kind() != Some(ExploreKind::File) {
            continue;
        }
        let call = item.call();
        let path = call.path();
        if !path.is_empty() {
            if !paths.iter().any(|seen| seen.as_str() == path) {
                paths.push(path.to_owned());
            }
        } else if matches!(call.name.as_str(), "exec" | "execute" | "bash") {
            for arg in command_args(call.string("command").unwrap_or("")) {
                if !paths.iter().any(|seen| seen.as_str() == arg) {
                    paths.push(arg.to_owned());
                }
            }
        }
    }
    paths
}

fn explore_file_count(members: &[&Item<'_>]) -> usize {
    let named = explore_file_paths(members).len();
    let unnamed = members
        .iter()
        .filter(|item| item.explore_kind() == Some(ExploreKind::File))
        .filter(|item| {
            let call = item.call();
            call.path().is_empty()
                && (!matches!(call.name.as_str(), "exec" | "execute" | "bash")
                    || command_args(call.string("command").unwrap_or("")).is_empty())
        })
        .count();
    named + unnamed
}

fn explore_file_names(members: &[&Item<'_>]) -> Vec<String> {
    let paths = explore_file_paths(members);
    let bases: Vec<&str> = paths.iter().map(|path| base_name(path)).collect();
    let mut names: Vec<String> = Vec::new();
    for path in &paths {
        let base = base_name(path);
        let name = if bases.iter().filter(|seen| **seen == base).count() > 1 {
            let parent = path.trim_end_matches('/').rsplit('/').nth(1).unwrap_or("");
            if parent.is_empty() {
                base.to_owned()
            } else {
                format!("{parent}/{base}")
            }
        } else {
            base.to_owned()
        };
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

fn explore_header(members: &[&Item<'_>]) -> Vec<Span> {
    explore_spans(members, true)
}

fn explore_section_header(members: &[&Item<'_>]) -> Vec<Span> {
    explore_spans(members, false)
}

fn explore_spans(members: &[&Item<'_>], names: bool) -> Vec<Span> {
    let count = |kind| {
        members
            .iter()
            .filter(|item| item.explore_kind() == Some(kind))
            .count()
    };
    let files = explore_file_count(members);
    let parts: Vec<String> = [
        (ExploreKind::File, FILE, files),
        (ExploreKind::Page, WEB_PAGE, count(ExploreKind::Page)),
        (ExploreKind::Skill, SKILL, count(ExploreKind::Skill)),
        (ExploreKind::Search, SEARCH, count(ExploreKind::Search)),
    ]
    .into_iter()
    .filter(|(_, _, total)| *total > 0)
    .map(|(_, noun, total)| counted(total, noun))
    .collect();
    let verb = if running(members) {
        "Exploring"
    } else {
        "Explored"
    };
    let mut spans = vec![
        span(t(verb), Tone::Text),
        span(format!(" {}", parts.join(t(", "))), Tone::Muted),
    ];
    if names {
        let names = explore_file_names(members);
        if !names.is_empty() {
            spans.push(span(" (", Tone::Muted));
            spans.extend(names.into_iter().map(|name| span(name, Tone::Path)));
            spans.push(span(")", Tone::Muted));
        }
    }
    spans
}

fn edit_header(members: &[&Item<'_>]) -> Vec<Span> {
    let verb = match (all_edits(members), running(members)) {
        (true, false) => "edited",
        (true, true) => "editing",
        (false, false) => "changed",
        (false, true) => "changing",
    };
    let (mut added, mut removed) = (0, 0);
    for item in members {
        if let Item::Edit { call, .. } = item
            && call.state == State::Done
        {
            let diff = call.diff.map(read_diff_lines).unwrap_or_default();
            let (a, r) = diff_counts(&diff);
            added += a;
            removed += r;
        }
    }
    let mut paths: Vec<&str> = Vec::new();
    for item in members {
        let path = item.call().path();
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    let mut spans = vec![span(format!("{} ", t(verb)), Tone::Text)];
    if paths.len() == 1 {
        spans.push(span(paths[0], Tone::Path));
    } else {
        spans.push(span(counted(paths.len(), FILE), Tone::Text));
    }
    let summary = format_counts(added, removed);
    if !summary.is_empty()
        && members
            .iter()
            .all(|item| item.call().state != State::Done || item.call().diff.is_some())
    {
        spans.push(span(" (", Tone::Muted));
        spans.push(span(summary, Tone::Text));
        spans.push(span(")", Tone::Muted));
    }
    if paths.len() > 1 {
        spans.push(span(" · ", Tone::Muted));
        spans.extend(paths.into_iter().map(|path| span(path, Tone::Path)));
    }
    spans
}

fn append_section(
    lines: &mut Vec<Line>,
    section: Section,
    items: &[&Item<'_>],
    nested: bool,
    headline: Option<&str>,
) {
    let members: Vec<&Item<'_>> = items
        .iter()
        .copied()
        .filter(|item| item.section() == section)
        .collect();
    match section {
        Section::Program => {
            for item in &members {
                if let Some(label) = row_label(item, headline) {
                    lines.push(header_line(
                        2,
                        state_mark(item.call().state),
                        vec![span(label, Tone::Text)],
                    ));
                }
            }
        }
        Section::Explore => {
            if nested {
                let states: Vec<State> = members.iter().map(|i| i.call().state).collect();
                lines.push(header_line(
                    2,
                    state_mark(group_state(&states)),
                    explore_section_header(&members),
                ));
            }
            for item in &members {
                let Item::Explore {
                    call,
                    label,
                    detail,
                    ..
                } = item
                else {
                    continue;
                };
                let text = [t(label), detail.as_str()]
                    .into_iter()
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                let spans = vec![span(text, Tone::Muted)];
                lines.push(Line {
                    indent: if nested { 3 } else { 1 },
                    mark: Some(match call.state {
                        State::Running => Mark::Running,
                        State::Failed => Mark::FailedMuted,
                        State::Done => Mark::DoneMuted,
                    }),
                    spans,
                    overflow: Overflow::Truncate,
                    hang: 0,
                    action: None,
                    disclosure: None,
                    body_of: None,
                });
            }
        }
        Section::Command => {
            for item in &members {
                if let Item::Command { call, command } = item {
                    match row_label(item, headline) {
                        Some(label) => {
                            lines.push(header_line(
                                2,
                                state_mark(call.state),
                                vec![span(label, Tone::Text)],
                            ));
                            append_command(lines, call, command, 4);
                        }
                        None => append_command(lines, call, command, 2),
                    }
                }
            }
        }
        Section::Edit => {
            let single = members.len() == 1;
            for item in &members {
                if let Item::Edit { call, write } = item {
                    append_edit(lines, call, *write, single);
                }
            }
        }
        Section::Check => {
            for item in &members {
                append_check(lines, item.call());
            }
        }
        Section::Agent => {
            for item in &members {
                if let Item::Agent { call, detail } = item {
                    append_agent(lines, call, detail);
                }
            }
        }
        Section::Tool => {
            for item in &members {
                append_tool(lines, item.call());
            }
        }
    }
}

fn append_agent(lines: &mut Vec<Line>, call: &Call<'_>, detail: &str) {
    if call.member.is_some() {
        append_card(lines, call, now_ms(), Detail::Expanded);
        return;
    }
    let (lead, detail) = agent_row(call, detail);
    let mut spans = vec![span(lead, Tone::Text)];
    if !detail.is_empty() {
        spans.push(span(format!(" · {detail}"), Tone::Muted));
    }
    lines.push(header_line(2, state_mark(call.state), spans));
    if call.state == State::Failed {
        append_error(lines, call, 4);
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn elapsed_text(ms: u64) -> String {
    match ms {
        0..1000 => "<1s".to_owned(),
        1000..60_000 => format!("{}s", ms / 1000),
        _ => format!("{}m{:02}s", ms / 60_000, (ms % 60_000) / 1000),
    }
}

fn append_card(lines: &mut Vec<Line>, call: &Call<'_>, now: u64, detail: Detail) {
    use crate::sanitize::safe;
    let Some(card) = call.member else {
        return;
    };
    let refused = rejected(card);
    let task = &card.task;
    let (status, state) = match &task.finished {
        Some(_) if refused => (t("Not started"), State::Failed),
        Some(finish) if finish.failed() => (t(finish.status), State::Failed),
        Some(finish) => (t(finish.status), State::Done),
        None if task.kind == TaskKind::Member(MemberTarget::Starting) => {
            (t("Starting"), State::Running)
        }
        None => (t("Running"), State::Running),
    };
    let elapsed = elapsed_text(
        task.finished
            .as_ref()
            .map_or(now, |finish| finish.at)
            .saturating_sub(task.started_at),
    );
    let provider = task.kind == TaskKind::Member(MemberTarget::Provider);
    let action =
        matches!(task.kind, TaskKind::Member(MemberTarget::Session(_))).then(|| task.id.clone());
    let agent = safe(task.agent.as_deref().expect("member task names its Agent"));
    let who = if provider {
        tf("Provider member: {name}", &[("name", &agent)])
    } else {
        tf("Agent: {name}", &[("name", &agent)])
    };
    let model = if provider || refused {
        None
    } else {
        let mut model = card
            .model
            .as_deref()
            .map_or_else(|| t("No model observed").to_owned(), safe);
        match &card.observation {
            Some(MemberConversationState::Loading) if card.model.is_none() => {
                model = t("Observing member...").to_owned();
            }
            Some(MemberConversationState::ReadError(_)) => {
                model = tf("{model} (observation unavailable)", &[("model", &model)]);
            }
            Some(MemberConversationState::Closed) => {
                model = tf("{model} (Session closed)", &[("model", &model)]);
            }
            _ if task.finished.is_some() && card.model.is_some() => {
                model = tf("{model} (last observed)", &[("model", &model)]);
            }
            _ => {}
        }
        Some(model)
    };
    let meta = match &model {
        Some(model) => format!("{model} · {status} · {elapsed}"),
        None => format!("{status} · {elapsed}"),
    };
    let first = |text: &str| {
        safe(
            text.lines()
                .find(|line| !line.trim().is_empty())
                .unwrap_or(""),
        )
    };
    let mark = state_mark(state);
    let line = |text: String, tone: Tone, overflow: Overflow| Line {
        action: action.clone(),
        ..body_line(4, text, tone, overflow)
    };
    let heading = vec![
        span(first(&task.label), Tone::Text),
        span(format!(" · {who}"), Tone::Muted),
    ];
    if detail == Detail::Collapsed {
        lines.push(Line {
            action: action.clone(),
            ..header_line(2, mark, heading)
        });
        lines.push(line(meta, Tone::Muted, Overflow::Truncate));
        return;
    }
    lines.push(Line {
        action: action.clone(),
        ..header_line(2, mark, heading)
    });
    lines.push(Line {
        hang: 6,
        ..line(
            tf("Task: {task}", &[("task", safe(&card.prompt).trim())]),
            Tone::Text,
            Overflow::Rows(3),
        )
    });
    lines.push(line(meta, Tone::Muted, Overflow::Truncate));
    let activity = if provider {
        Some(t("Activity: not observed on this attachment").to_owned())
    } else {
        card.activity
            .as_deref()
            .map(|activity| tf("Activity: {activity}", &[("activity", &first(activity))]))
    };
    if let Some(activity) = activity {
        lines.push(line(activity, Tone::Muted, Overflow::Truncate));
    }
    if let Some(finish) = &task.finished {
        let tone = if finish.failed() {
            Tone::Danger
        } else {
            Tone::Text
        };
        let summary = if refused {
            let reason = call.result.unwrap_or(&finish.text);
            tf("Reason: {reason}", &[("reason", safe(reason).trim())])
        } else {
            tf("Result: {result}", &[("result", safe(&finish.text).trim())])
        };
        lines.push(Line {
            hang: 8,
            ..line(summary, tone, Overflow::Rows(6))
        });
    }
    lines.push(if provider {
        line(
            t("Controlled by the leader").to_owned(),
            Tone::Muted,
            Overflow::Truncate,
        )
    } else if action.is_some() {
        line(
            t("› Open member conversation").to_owned(),
            Tone::Path,
            Overflow::Truncate,
        )
    } else {
        return;
    });
}

fn append_command(lines: &mut Vec<Line>, call: &Call<'_>, command: &str, indent: usize) {
    let mut spans = highlight_command(command);
    if call.background() {
        spans.push(span(t(" (detached)"), Tone::Muted));
    }
    lines.push(Line {
        indent,
        mark: Some(match call.state {
            State::Running => Mark::Running,
            State::Failed => Mark::CommandFailed,
            State::Done => Mark::Command,
        }),
        spans,
        overflow: Overflow::Whole,
        hang: 0,
        action: None,
        disclosure: None,
        body_of: None,
    });
    if call.state == State::Running || (call.background() && call.state == State::Done) {
        return;
    }
    let output = output_lines(call.result);
    if !output.is_empty() {
        let tone = if call.state == State::Failed {
            Tone::Danger
        } else {
            Tone::Muted
        };
        lines.push(body_line(
            indent + 2,
            output.join("\n"),
            tone,
            Overflow::Tail,
        ));
    }
}

fn append_edit(lines: &mut Vec<Line>, call: &Call<'_>, write: bool, single: bool) {
    let diff = call
        .diff
        .filter(|_| call.state == State::Done)
        .map(read_diff_lines)
        .unwrap_or_default();
    let (added, removed) = diff_counts(&diff);
    let label = if write {
        if call.state == State::Done
            && call
                .diff
                .is_some_and(|diff| diff.starts_with("--- /dev/null\n"))
        {
            "Create"
        } else {
            "Write"
        }
    } else if single && call.state == State::Done {
        "Edited"
    } else {
        "Edit"
    };
    let mut spans = vec![
        span(format!("{} ", t(label)), Tone::Text),
        span(call.path(), Tone::Path),
    ];
    if added > 0 {
        spans.push(span(format!(" +{added}"), Tone::Success));
    }
    if removed > 0 {
        spans.push(span(format!(" -{removed}"), Tone::Danger));
    }
    lines.push(header_line(2, state_mark(call.state), spans));
    match call.state {
        State::Failed => append_error(lines, call, 4),
        State::Running => {}
        State::Done => {
            if call.diff.is_none() {
                lines.push(body_line(
                    4,
                    t("Before/after comparison is unavailable for this record."),
                    Tone::Muted,
                    Overflow::Wrap,
                ));
            } else if diff.is_empty() {
                lines.push(body_line(
                    4,
                    t("No content changes."),
                    Tone::Muted,
                    Overflow::Wrap,
                ));
            } else {
                append_diff(lines, &diff, false);
            }
        }
    }
}

fn append_check(lines: &mut Vec<Line>, call: &Call<'_>) {
    lines.push(header_line(
        2,
        state_mark(call.state),
        vec![span(t("Checked on background task"), Tone::Text)],
    ));
    let body = if call.state == State::Running {
        t("Waiting…").to_owned()
    } else {
        first_line(call.result)
    };
    if !body.is_empty() {
        lines.push(body_line(4, body, Tone::Muted, Overflow::Truncate));
    }
}

fn append_tool(lines: &mut Vec<Line>, call: &Call<'_>) {
    let detail = summarize_input(call.input);
    let mut spans = vec![span(capitalize(&call.name), Tone::Text)];
    if !detail.is_empty() {
        spans.push(span(format!(" · {detail}"), Tone::Muted));
    }
    lines.push(header_line(2, state_mark(call.state), spans));
    if call.state == State::Failed {
        append_error(lines, call, 4);
    }
}

fn append_error(lines: &mut Vec<Line>, call: &Call<'_>, indent: usize) {
    let text = first_line(call.result);
    if !text.is_empty() {
        lines.push(body_line(indent, text, Tone::Danger, Overflow::Truncate));
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DiffLine {
    Gap(usize),
    Line {
        marker: char,
        old: usize,
        new: usize,
        text: String,
    },
}

fn append_diff(lines: &mut Vec<Line>, diff: &[DiffLine], compare: bool) {
    let shown = if diff.len() <= DIFF_MAX_LINES + 1 {
        diff
    } else {
        &diff[..DIFF_MAX_LINES]
    };
    let width = shown
        .iter()
        .filter_map(|line| match line {
            DiffLine::Line { old, new, .. } => Some(old.max(new).to_string().len()),
            _ => None,
        })
        .max()
        .unwrap_or(0)
        .max(LINE_NUMBER_MIN_WIDTH);
    if compare {
        lines.push(body_line(
            4,
            format!(
                "{:>width$} {:>width$}   {}",
                t("Old"),
                t("New"),
                t("Changes")
            ),
            Tone::Muted,
            Overflow::Truncate,
        ));
    }
    for line in shown {
        let DiffLine::Line {
            marker,
            old,
            new,
            text,
        } = line
        else {
            if let DiffLine::Gap(skipped) = line {
                if !compare {
                    lines.push(body_line(4, "...", Tone::Muted, Overflow::Truncate));
                } else if *skipped > 0 {
                    lines.push(body_line(
                        4,
                        tf(
                            "… {count} unchanged lines",
                            &[("count", &skipped.to_string())],
                        ),
                        Tone::Muted,
                        Overflow::Truncate,
                    ));
                }
            }
            continue;
        };
        let number = |n: usize| {
            if n > 0 {
                format!("{n:>width$}")
            } else {
                " ".repeat(width)
            }
        };
        let numbers = if compare {
            format!("{} {} ", number(*old), number(*new))
        } else {
            format!("{} ", number(if *marker == '-' { *old } else { *new }))
        };
        let tone = match marker {
            '+' if compare => Tone::DiffAdd,
            '-' if compare => Tone::DiffRemove,
            '+' => Tone::Success,
            '-' => Tone::Danger,
            _ => Tone::Text,
        };
        lines.push(Line {
            indent: 4,
            mark: None,
            spans: vec![
                span(numbers.clone(), Tone::Muted),
                span(
                    format!(
                        "{}  ",
                        if *marker == '-' && compare {
                            '−'
                        } else {
                            *marker
                        }
                    ),
                    if *marker == '-' {
                        Tone::Danger
                    } else if *marker == '+' {
                        Tone::Success
                    } else {
                        Tone::Text
                    },
                ),
                span(text, tone),
            ],
            overflow: Overflow::Wrap,
            hang: numbers.len() + 3,
            action: None,
            disclosure: None,
            body_of: None,
        });
    }
    let hidden = diff.len() - shown.len();
    if hidden > 0 {
        lines.push(body_line(
            4,
            tf("… +{count} lines", &[("count", &hidden.to_string())]),
            Tone::Muted,
            Overflow::Truncate,
        ));
    }
}

fn read_diff_lines(diff: &str) -> Vec<DiffLine> {
    let mut lines = Vec::new();
    let mut numbers: Option<(usize, usize)> = None;
    for line in diff.split('\n') {
        if let Some(header) = hunk_header(line) {
            let previous = numbers.map_or(1, |(old, _)| old);
            lines.push(DiffLine::Gap(header.0.saturating_sub(previous)));
            numbers = Some(header);
            continue;
        }
        let Some((old, new)) = numbers.as_mut() else {
            continue;
        };
        if line.is_empty() || line.starts_with('\\') {
            continue;
        }
        let (marker, old, new) = match line.as_bytes()[0] {
            b'+' => ('+', 0, post_increment(new)),
            b'-' => ('-', post_increment(old), 0),
            b' ' => (' ', post_increment(old), post_increment(new)),
            _ => continue,
        };
        lines.push(DiffLine::Line {
            marker,
            old,
            new,
            text: line[1..].to_owned(),
        });
    }
    lines
}

fn post_increment(value: &mut usize) -> usize {
    *value += 1;
    *value - 1
}

fn hunk_header(line: &str) -> Option<(usize, usize)> {
    let rest = line.strip_prefix("@@ -")?;
    let (old, rest) = rest.split_once(" +")?;
    let (new, _) = rest.split_once(" @@")?;
    let start = |range: &str| range.split(',').next()?.parse().ok();
    Some((start(old)?, start(new)?))
}

fn diff_counts(lines: &[DiffLine]) -> (usize, usize) {
    lines
        .iter()
        .fold((0, 0), |(added, removed), line| match line {
            DiffLine::Line { marker: '+', .. } => (added + 1, removed),
            DiffLine::Line { marker: '-', .. } => (added, removed + 1),
            _ => (added, removed),
        })
}

fn format_counts(added: usize, removed: usize) -> String {
    [
        (added > 0).then(|| format!("+{added}")),
        (removed > 0).then(|| format!("-{removed}")),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ")
}

fn all_edits(members: &[&Item<'_>]) -> bool {
    members
        .iter()
        .all(|item| matches!(item, Item::Edit { write: false, .. }))
}

fn group_state(states: &[State]) -> State {
    if states.contains(&State::Running) {
        State::Running
    } else if states.iter().all(|s| *s == State::Failed) {
        State::Failed
    } else {
        State::Done
    }
}

fn state_mark(state: State) -> Mark {
    match state {
        State::Running => Mark::Running,
        State::Done => Mark::Done,
        State::Failed => Mark::Failed,
    }
}

fn ordered_sections(items: &[&Item<'_>]) -> Vec<Section> {
    let mut sections = Vec::new();
    for item in items {
        if !sections.contains(&item.section()) {
            sections.push(item.section());
        }
    }
    sections
}

fn section_runs<'b, 'a>(items: &[&'b Item<'a>]) -> Vec<Vec<&'b Item<'a>>> {
    let mut runs: Vec<Vec<&Item<'_>>> = Vec::new();
    for item in items.iter().copied() {
        match runs.last_mut() {
            Some(run) if run[0].section() == item.section() => run.push(item),
            _ => runs.push(vec![item]),
        }
    }
    runs
}

type Noun = (&'static str, &'static str);

const FILE: Noun = ("1 file", "{count} files");
const WEB_PAGE: Noun = ("1 web page", "{count} web pages");
const SKILL: Noun = ("1 skill", "{count} skills");
const SEARCH: Noun = ("1 search", "{count} searches");
const COMMAND: Noun = ("1 command", "{count} commands");
const TASK: Noun = ("1 task", "{count} tasks");
const TOOL: Noun = ("1 tool", "{count} tools");
const TOOL_CALL: Noun = ("1 tool call", "{count} tool calls");
const AGENT: Noun = ("1 agent", "{count} agents");
const DELEGATION: Noun = ("1 delegation rejected", "{count} delegations rejected");

fn counted(count: usize, (one, other): Noun) -> String {
    if count == 1 {
        t(one).to_owned()
    } else {
        tf(other, &[("count", &count.to_string())])
    }
}

fn command_program(command: &str) -> Option<String> {
    let line = first_line(Some(command));
    let mut chars = line.trim_start().chars().peekable();
    loop {
        let mut word = String::new();
        let mut quote = None;
        while let Some(ch) = chars.next() {
            match ch {
                '\'' | '"' if quote == Some(ch) => quote = None,
                '\'' | '"' if quote.is_none() => quote = Some(ch),
                '\\' if quote != Some('\'')
                    && chars
                        .peek()
                        .is_some_and(|next| next.is_whitespace() || matches!(next, '\'' | '"')) =>
                {
                    word.push(chars.next()?);
                }
                ch if quote.is_none() && (ch.is_whitespace() || "|;&<>".contains(ch)) => break,
                ch => word.push(ch),
            }
        }
        if word.is_empty() || quote.is_some() {
            return None;
        }
        if !word.contains('=') {
            return Some(word.rsplit(['/', '\\']).next()?.to_owned());
        }
        while chars.peek().is_some_and(|ch| ch.is_whitespace()) {
            chars.next();
        }
    }
}

fn single_label(roots: &[&Item<'_>], children: &[&Item<'_>]) -> Option<String> {
    let [item] = roots else {
        return None;
    };
    match item.section() {
        Section::Command if children.is_empty() => item.call().title(),
        Section::Program => item.call().title(),
        _ => None,
    }
}

fn row_label(item: &Item<'_>, headline: Option<&str>) -> Option<String> {
    if !matches!(item, Item::Command { .. } | Item::Program { .. }) {
        return None;
    }
    item.call()
        .title()
        .filter(|label| Some(label.as_str()) != headline)
}

fn agent_row(call: &Call<'_>, detail: &str) -> (String, String) {
    match call.agent_name() {
        Some(name) => (name, call.title().unwrap_or_default()),
        None => (
            t("Agent").to_owned(),
            call.title().unwrap_or_else(|| detail.to_owned()),
        ),
    }
}

fn labelled_header(label: &str, header: &[Span]) -> Vec<Span> {
    let mut spans = vec![span(label.to_owned(), Tone::Text)];
    spans.extend(header.iter().skip(1).cloned());
    spans
}

fn highlight_command(command: &str) -> Vec<Span> {
    let mut spans = Vec::new();
    let mut expect_program = true;
    let mut rest = command;
    while let Some(c) = rest.chars().next() {
        let take = |len: usize| (&rest[..len], &rest[len..]);
        let (text, tone, next) = if c.is_whitespace() {
            let len = rest
                .find(|c: char| !c.is_whitespace())
                .unwrap_or(rest.len());
            let (text, next) = take(len);
            (text, Tone::Text, next)
        } else if c == '"' || c == '\'' {
            let mut end = rest.len();
            let mut escaped = false;
            for (i, ch) in rest.char_indices().skip(1) {
                if c == '"' && !escaped && ch == '\\' {
                    escaped = true;
                    continue;
                }
                if ch == c && !escaped {
                    end = i + 1;
                    break;
                }
                escaped = false;
            }
            let (text, next) = take(end);
            expect_program = false;
            (text, Tone::Quoted, next)
        } else if let Some(len) = operator_len(rest) {
            let (text, next) = take(len);
            expect_program = !text.contains(['<', '>']);
            (text, Tone::Operator, next)
        } else {
            let len = rest
                .find(|c: char| c.is_whitespace() || "\"'|;&<>".contains(c))
                .unwrap_or(rest.len())
                .max(c.len_utf8());
            let (text, next) = take(len);
            let tone = if expect_program && !text.contains('=') {
                expect_program = false;
                Tone::Program
            } else if text.starts_with('-') {
                Tone::Flag
            } else {
                Tone::Text
            };
            (text, tone, next)
        };
        spans.push(span(text, tone));
        rest = next;
    }
    spans
}

fn operator_len(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let digit = bytes[0].is_ascii_digit();
    let at = usize::from(digit);
    match (bytes.get(at), bytes.get(at + 1), bytes.get(at + 2)) {
        (Some(b'>'), Some(b'&'), Some(d)) if d.is_ascii_digit() => Some(at + 3),
        (Some(b'>'), Some(b'>'), _) => Some(at + 2),
        (Some(b'>'), _, _) => Some(at + 1),
        _ if digit => None,
        (Some(b'&'), Some(b'&'), _) | (Some(b'|'), Some(b'|'), _) => Some(2),
        (Some(b'|' | b';' | b'&' | b'<'), _, _) => Some(1),
        _ => None,
    }
}

fn normalize(text: &str) -> String {
    crate::sanitize::safe(&text.replace("\r\n", "\n").replace('\r', "\n"))
}

fn output_lines(text: Option<&str>) -> Vec<String> {
    let Some(text) = text else {
        return Vec::new();
    };
    let mut lines: Vec<String> = normalize(text)
        .split('\n')
        .map(|line| line.trim_end().to_owned())
        .collect();
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    let leading = lines.iter().take_while(|line| line.is_empty()).count();
    lines.drain(..leading);
    lines
}

fn first_line(text: Option<&str>) -> String {
    output_lines(text).into_iter().next().unwrap_or_default()
}

fn glob_files(result: Option<&str>) -> impl Iterator<Item = &str> {
    let text = result.unwrap_or("").trim();
    let none = text.is_empty() || text == "No files matched the pattern.";
    text.split('\n')
        .map(str::trim)
        .enumerate()
        .filter(move |(i, line)| {
            !none && !line.is_empty() && !(*i == 0 && line.starts_with("Matched "))
        })
        .map(|(_, line)| line)
}

fn grep_matches(result: Option<&str>) -> impl Iterator<Item = &str> {
    result
        .unwrap_or("")
        .split('\n')
        .filter(|line| line.starts_with("  ") && !line.trim().is_empty())
        .map(str::trim)
}

fn summarize_input(input: Option<&Value>) -> String {
    let Some(object) = input.and_then(Value::as_object) else {
        return String::new();
    };
    let collapse = |value: &str| value.split_whitespace().collect::<Vec<_>>().join(" ");
    [
        "command",
        "path",
        "file_path",
        "pattern",
        "url",
        "query",
        "skill_name",
        "action",
    ]
    .iter()
    .find_map(|key| {
        object
            .get(*key)
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
    })
    .or_else(|| object.values().find_map(Value::as_str))
    .map(collapse)
    .unwrap_or_default()
}

fn base_name(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    trimmed.rsplit('/').next().unwrap_or(trimmed)
}

fn quote(value: &str) -> String {
    if value.is_empty() {
        String::new()
    } else {
        format!("\"{value}\"")
    }
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

pub fn activity_label(row: &ViewRow) -> Option<String> {
    if row.kind != RowKind::ToolCall {
        return None;
    }
    let call = Call::of(row);
    if let Some(title) = call.title() {
        return Some(title);
    }
    Some(match call.name.as_str() {
        "read" => t("Reading file").to_owned(),
        "grep" | "glob" | "websearch" | "web_search" => t("Searching").to_owned(),
        "edit" | "write" => t("Editing file").to_owned(),
        "exec" | "bash" | "execute" => t("Running command").to_owned(),
        _ => t("Running tool").to_owned(),
    })
}

pub fn render_group(group: &ToolGroup, width: usize, p: &Palette, spinner: &str) -> Vec<String> {
    lay_out_group(group, width, p, spinner).0
}

pub fn disclosure_at<'a>(
    group: &'a ToolGroup,
    width: usize,
    p: &Palette,
    row: usize,
) -> Option<(&'a str, bool)> {
    let (_, starts) = lay_out_group(group, width, p, RUNNING_MARK);
    let at = starts.binary_search(&row).ok()?;
    group.lines()[at]
        .disclosure
        .as_ref()
        .map(|(id, open)| (id.as_str(), *open))
}

pub fn disclosure_rows(group: &ToolGroup, width: usize, p: &Palette) -> Vec<usize> {
    let (_, starts) = lay_out_group(group, width, p, RUNNING_MARK);
    starts
        .into_iter()
        .zip(group.lines())
        .filter_map(|(start, line)| line.disclosure.as_ref().map(|_| start))
        .collect()
}

pub fn body_disclosure_at<'a>(
    group: &'a ToolGroup,
    width: usize,
    p: &Palette,
    row: usize,
) -> Option<(&'a str, usize)> {
    let (rows, starts) = lay_out_group(group, width, p, RUNNING_MARK);
    if row >= rows.len() {
        return None;
    }
    let line = starts
        .partition_point(|start| *start <= row)
        .checked_sub(1)?;
    let node = group.lines()[line].body_of.as_deref()?;
    let header = group
        .lines()
        .iter()
        .position(|line| line.disclosure.as_ref().is_some_and(|(id, _)| id == node))?;
    Some((node, starts[header]))
}

pub fn action_at<'a>(
    group: &'a ToolGroup,
    width: usize,
    p: &Palette,
    row: usize,
) -> Option<&'a str> {
    let (rows, starts) = lay_out_group(group, width, p, RUNNING_MARK);
    if row >= rows.len() {
        return None;
    }
    let line = starts
        .partition_point(|start| *start <= row)
        .checked_sub(1)?;
    group.lines()[line].action.as_deref()
}

pub fn card_actions(group: &ToolGroup) -> Vec<&str> {
    let mut actions: Vec<&str> = Vec::new();
    for action in group
        .lines()
        .iter()
        .filter_map(|line| line.action.as_deref())
    {
        if actions.last() != Some(&action) {
            actions.push(action);
        }
    }
    actions
}

pub fn card_rows(
    group: &ToolGroup,
    width: usize,
    p: &Palette,
    action: &str,
) -> Option<(usize, usize)> {
    let (rows, starts) = lay_out_group(group, width, p, RUNNING_MARK);
    let lines = group.lines();
    let first = lines
        .iter()
        .position(|line| line.action.as_deref() == Some(action))?;
    let end = lines[first + 1..]
        .iter()
        .position(|line| line.mark.is_some() && line.indent <= lines[first].indent)
        .map_or(rows.len(), |offset| starts[first + 1 + offset]);
    Some((starts[first], end))
}

fn lay_out_group(
    group: &ToolGroup,
    width: usize,
    p: &Palette,
    spinner: &str,
) -> (Vec<String>, Vec<usize>) {
    let lines = group.lines();
    let mut rows = Vec::new();
    let mut starts = Vec::with_capacity(lines.len());
    for (at, line) in lines.iter().enumerate() {
        starts.push(rows.len());
        let disclosure = line
            .disclosure
            .as_ref()
            .map(|(_, open)| if *open { "▾" } else { "▸" });
        let mark = line.mark.map(|mark| mark_text(mark, spinner, p));
        let lead = line.indent
            + if mark.is_some() {
                if group.interactive { 4 } else { 2 }
            } else {
                0
            };
        let rest_indent = line.indent + line.hang;
        let first_width = width.saturating_sub(lead).max(1);
        let laid = if at == 0 && line.spans.iter().any(|span| span.tone == Tone::Path) {
            vec![layout_paths(&line.spans, first_width)]
        } else {
            layout(
                &line.spans,
                first_width,
                width.saturating_sub(rest_indent).max(1),
                line.overflow,
            )
        };
        if line.overflow == Overflow::Tail {
            let hidden = hidden_lines(&line.spans, width.saturating_sub(lead).max(1));
            if hidden > 0 {
                let note = tf("… +{count} lines", &[("count", &hidden.to_string())]);
                rows.push(format!("{}{}", " ".repeat(lead), fg(&note, &p.muted)));
            }
        }
        for (index, cells) in laid.iter().enumerate() {
            let prefix = if index == 0 {
                match &mark {
                    Some(mark) if group.interactive => format!(
                        "{}{} {mark} ",
                        " ".repeat(line.indent),
                        fg(disclosure.unwrap_or(" "), &p.text)
                    ),
                    Some(mark) => format!("{}{mark} ", " ".repeat(line.indent)),
                    None => " ".repeat(line.indent),
                }
            } else {
                " ".repeat(rest_indent)
            };
            rows.push(format!("{prefix}{}", paint_cells(cells, p)));
        }
    }
    (rows, starts)
}

fn mark_text(mark: Mark, spinner: &str, p: &Palette) -> String {
    let (glyph, color, bold) = match mark {
        Mark::Running => (spinner, &p.accent, false),
        Mark::Done => (DONE_MARK, &p.success, false),
        Mark::Failed => (FAILED_MARK, &p.danger, false),
        Mark::DoneMuted => (DONE_MARK, &p.muted, false),
        Mark::FailedMuted => (FAILED_MARK, &p.muted, false),
        Mark::Command => (SHELL_MARK, &p.success, true),
        Mark::CommandFailed => (SHELL_MARK, &p.danger, true),
    };
    paint(
        glyph,
        Paint {
            fg: Some(color),
            bold,
            ..Paint::default()
        },
    )
}

type Cell = (String, Tone, usize);

fn paint_cells(cells: &[Cell], p: &Palette) -> String {
    let mut out = String::new();
    let mut index = 0;
    while index < cells.len() {
        let tone = cells[index].1;
        let mut text = String::new();
        while index < cells.len() && cells[index].1 == tone {
            text.push_str(&cells[index].0);
            index += 1;
        }
        let (color, bold, underline) = match tone {
            Tone::Text => (&p.text, false, false),
            Tone::Muted | Tone::Operator => (&p.muted, false, false),
            Tone::Success | Tone::Quoted => (&p.success, false, false),
            Tone::Danger => (&p.danger, false, false),
            Tone::DiffAdd => (&p.success, false, false),
            Tone::DiffRemove => (&p.danger, false, false),
            Tone::Path => (&p.accent, false, true),
            Tone::Program => (&p.text, true, false),
            Tone::Flag => (&p.warning, false, false),
        };
        out.push_str(&paint(
            &text,
            Paint {
                fg: Some(color),
                bg: match tone {
                    Tone::DiffAdd => p.diff_add.as_deref(),
                    Tone::DiffRemove => p.diff_remove.as_deref(),
                    _ => None,
                },
                bold,
                underline,
                ..Paint::default()
            },
        ));
    }
    out
}

fn layout(
    spans: &[Span],
    first_width: usize,
    rest_width: usize,
    overflow: Overflow,
) -> Vec<Vec<Cell>> {
    if overflow == Overflow::Truncate {
        let cells: Vec<Cell> = spans
            .iter()
            .flat_map(|s| cells_of(&s.text.replace(['\r', '\n'], " "), s.tone))
            .collect();
        let total: usize = cells.iter().map(|c| c.2).sum();
        return vec![if total <= first_width {
            cells
        } else {
            ellipsize(&cells, first_width)
        }];
    }
    let mut sources: Vec<Vec<(String, Tone)>> = vec![Vec::new()];
    for s in spans {
        for (index, part) in normalize(&s.text).split('\n').enumerate() {
            if index > 0 {
                sources.push(Vec::new());
            }
            if !part.is_empty()
                && let Some(line) = sources.last_mut()
            {
                line.push((part.to_owned(), s.tone));
            }
        }
    }
    let widest = first_width.max(rest_width);
    let rows_of = |source: &[(String, Tone)], index: usize, tail: bool, max_rows: usize| {
        let mut cells: Vec<Cell> = source
            .iter()
            .flat_map(|(t, tone)| cells_of(t, *tone))
            .collect();
        let budget = max_rows.saturating_mul(widest);
        if cells.len() > budget {
            if tail {
                cells.drain(..cells.len() - budget);
            } else {
                cells.truncate(budget);
            }
        }
        wrap(
            &cells,
            if index == 0 { first_width } else { rest_width },
            rest_width,
        )
    };
    if overflow == Overflow::Tail {
        let mut rows: Vec<Vec<Cell>> = Vec::new();
        for (index, source) in sources.iter().enumerate().rev() {
            if rows.len() >= TAIL_MAX_ROWS {
                break;
            }
            let mut wrapped = rows_of(source, index, true, TAIL_MAX_ROWS);
            wrapped.append(&mut rows);
            rows = wrapped;
        }
        let excess = rows.len().saturating_sub(TAIL_MAX_ROWS);
        rows.drain(..excess);
        return rows;
    }
    if overflow == Overflow::Whole {
        return sources
            .iter()
            .enumerate()
            .flat_map(|(index, source)| rows_of(source, index, false, usize::MAX))
            .collect();
    }
    let cap = match overflow {
        Overflow::Rows(rows) => rows,
        _ => WRAP_MAX_ROWS,
    };
    let mut rows: Vec<Vec<Cell>> = Vec::new();
    for (index, source) in sources.iter().enumerate() {
        if rows.len() > cap {
            break;
        }
        rows.extend(rows_of(source, index, false, cap + 1));
    }
    if rows.len() <= cap {
        return rows;
    }
    rows.truncate(cap);
    if let Some(last) = rows.last_mut() {
        *last = ellipsize(last, rest_width);
    }
    rows
}

fn layout_paths(spans: &[Span], width: usize) -> Vec<Cell> {
    let first = spans
        .iter()
        .position(|span| span.tone == Tone::Path)
        .unwrap();
    let end = spans
        .iter()
        .rposition(|span| span.tone == Tone::Path)
        .unwrap()
        + 1;
    let cells = |spans: &[Span]| -> Vec<Cell> {
        spans
            .iter()
            .flat_map(|span| cells_of(&span.text.replace(['\r', '\n'], " "), span.tone))
            .collect()
    };
    let prefix = cells(&spans[..first]);
    let suffix = cells(&spans[end..]);
    let paths = &spans[first..end];
    let separator = cells_of(t(", "), Tone::Muted);
    let mut visible = Vec::new();
    let mut best = None;
    for (index, path) in paths.iter().enumerate() {
        if index > 0 {
            visible.extend(separator.clone());
        }
        visible.extend(cells(std::slice::from_ref(path)));
        let remaining = paths.len() - index - 1;
        let mut row = prefix.clone();
        row.extend(visible.clone());
        if remaining > 0 {
            row.extend(separator.clone());
            row.extend(cells_of(
                &tf("… {count} more", &[("count", &remaining.to_string())]),
                Tone::Muted,
            ));
        }
        row.extend(suffix.clone());
        if row.iter().map(|cell| cell.2).sum::<usize>() <= width {
            best = Some(row);
        }
    }
    if let Some(row) = best {
        return row;
    }
    let mut tail = Vec::new();
    if paths.len() > 1 {
        tail.extend(separator);
        tail.extend(cells_of(
            &tf(
                "… {count} more",
                &[("count", &(paths.len() - 1).to_string())],
            ),
            Tone::Muted,
        ));
    }
    tail.extend(suffix);
    let fixed = prefix.iter().chain(&tail).map(|cell| cell.2).sum::<usize>();
    let mut row = prefix;
    row.extend(ellipsize(
        &cells(&paths[..1]),
        width.saturating_sub(fixed).max(1),
    ));
    row.extend(tail);
    if row.iter().map(|cell| cell.2).sum::<usize>() > width {
        row = ellipsize(&row, width);
    }
    row
}

fn hidden_lines(spans: &[Span], width: usize) -> usize {
    let text: String = spans.iter().map(|s| s.text.as_str()).collect();
    let text = normalize(&text);
    let mut rows = 0;
    let mut hidden = text.split('\n').count();
    for line in text.rsplit('\n') {
        if rows >= TAIL_MAX_ROWS {
            break;
        }
        rows += display_width(line).div_ceil(width).max(1);
        hidden -= 1;
    }
    hidden
}

fn cells_of(text: &str, tone: Tone) -> Vec<Cell> {
    text.graphemes(true)
        .map(|g| (g.to_owned(), tone, display_width(g)))
        .collect()
}

fn ellipsize(cells: &[Cell], width: usize) -> Vec<Cell> {
    let budget = width.saturating_sub(1);
    let mut used = 0;
    let mut row: Vec<Cell> = cells
        .iter()
        .take_while(|cell| {
            used += cell.2;
            used <= budget
        })
        .cloned()
        .collect();
    let tone = cells.last().map_or(Tone::Muted, |cell| cell.1);
    row.push(("…".to_owned(), tone, 1));
    row
}

fn wrap(cells: &[Cell], first_width: usize, rest_width: usize) -> Vec<Vec<Cell>> {
    let mut rows = Vec::new();
    let mut start = 0;
    let mut limit = first_width;
    while start < cells.len() {
        let mut used = 0;
        let mut end = start;
        let mut last_space = None;
        while end < cells.len() && used + cells[end].2 <= limit {
            if cells[end].0 == " " {
                last_space = Some(end);
            }
            used += cells[end].2;
            end += 1;
        }
        if end == cells.len() {
            rows.push(cells[start..].to_vec());
            break;
        }
        if end == start {
            end = start + 1;
        } else if let Some(space) = last_space.filter(|space| *space > start) {
            end = space;
        }
        rows.push(cells[start..end].to_vec());
        start = if cells.get(end).is_some_and(|c| c.0 == " ") {
            end + 1
        } else {
            end
        };
        limit = rest_width;
    }
    if rows.is_empty() {
        rows.push(Vec::new());
    }
    rows
}
