use crate::ui::commands::Command;
use crate::ui::i18n::t;
use crate::ui::line_input::window;
use crate::ui::render::panel::IDLE_MARKER;
use crate::ui::text::{display_width, truncate_cells};
use crate::ui::theme::Palette;
use crate::ui::theme::ansi::{Paint, fg, paint};

const ROW_INDENT: usize = 2;
const DETAIL_GAP: usize = 2;
const STATUS_WIDTH: usize = 2;
const ESC_CLOSE: &str = "esc close";

#[derive(Debug, Clone)]
pub enum Kind {
    Heading,
    Item,
    Command(&'static Command),
    Skill { reference: String },
}

#[derive(Debug, Clone)]
pub struct Row {
    pub kind: Kind,
    pub label: String,
    pub detail: String,
    pub key: Option<String>,
    pub unavailable: bool,
    pub active: bool,
}

impl Row {
    pub fn selectable(&self) -> bool {
        !matches!(self.kind, Kind::Heading)
    }
}

pub fn title_plain(text: &str, inner: usize, p: &Palette) -> String {
    paint(
        &truncate_cells(text, inner),
        Paint {
            fg: Some(&p.accent),
            bold: true,
            ..Paint::default()
        },
    )
}

pub fn title(text: &str, inner: usize, p: &Palette) -> String {
    let close = t(ESC_CLOSE);
    let head = truncate_cells(text, title_room(inner));
    let styled = paint(
        &head,
        Paint {
            fg: Some(&p.accent),
            bold: true,
            ..Paint::default()
        },
    );
    let gap = inner.saturating_sub(display_width(&head) + display_width(close));
    if gap < 2 {
        return styled;
    }
    format!("{styled}{}{}", " ".repeat(gap), fg(close, &p.faint))
}

pub fn title_room(inner: usize) -> usize {
    inner.saturating_sub(display_width(t(ESC_CLOSE)) + 2).max(1)
}

#[derive(Debug, Clone, Copy)]
pub struct Columns {
    label: usize,
    status: bool,
}

impl Columns {
    pub fn of(rows: &[Row], inner: usize) -> Self {
        let marker = display_width(t(UNAVAILABLE));
        let widest = |f: &dyn Fn(&Row) -> Option<usize>| {
            rows.iter()
                .filter(|r| r.selectable())
                .filter_map(f)
                .max()
                .unwrap_or(0)
        };
        let label = widest(&|r| {
            (!r.detail.is_empty())
                .then(|| display_width(&r.label) + if r.unavailable { marker } else { 0 })
        });
        let command = widest(&|r| match r.kind {
            Kind::Command(command) => Some(
                display_width(command.name)
                    + 1
                    + if r.unavailable {
                        marker + usize::from(command.argument.is_some())
                    } else {
                        0
                    }
                    + DETAIL_GAP,
            ),
            _ => None,
        });
        let room = inner.saturating_sub(ROW_INDENT);
        Self {
            label: (label + DETAIL_GAP).min((room / 2).max(command).min(room).max(1)),
            status: rows.iter().any(|row| row.active),
        }
    }

    pub fn detail(&self) -> usize {
        ROW_INDENT + if self.status { STATUS_WIDTH } else { 0 } + self.label
    }
}

const UNAVAILABLE: &str = " (unavailable)";

pub struct RowEdit {
    pub draft: String,
    pub cursor: usize,
}

impl RowEdit {
    pub fn new(draft: &str, cursor: usize) -> Self {
        Self {
            draft: draft.to_owned(),
            cursor,
        }
    }
}

pub fn panel_row(row: &Row, selected: bool, inner: usize, columns: Columns, p: &Palette) -> String {
    panel_row_caret(row, None, selected, inner, columns, p).0
}

pub fn panel_row_caret(
    row: &Row,
    edit: Option<&RowEdit>,
    selected: bool,
    inner: usize,
    columns: Columns,
    p: &Palette,
) -> (String, Option<usize>) {
    if !row.selectable() {
        return (
            paint(
                &truncate_cells(&row.label, inner),
                Paint {
                    fg: Some(&p.muted),
                    bold: true,
                    ..Paint::default()
                },
            ),
            None,
        );
    }
    let marker = if row.unavailable { t(UNAVAILABLE) } else { "" };
    let marker_width = display_width(marker);
    let status = if columns.status {
        if row.active { "● " } else { "  " }
    } else {
        ""
    };
    let status_width = display_width(status);
    let key = row
        .key
        .as_deref()
        .map(|key| format!("{}{key}", " ".repeat(DETAIL_GAP)))
        .filter(|key| {
            ROW_INDENT
                + status_width
                + display_width(&row.label)
                + marker_width
                + display_width(key)
                <= inner
        })
        .unwrap_or_default();
    let room = inner
        .saturating_sub(ROW_INDENT + status_width + display_width(&key))
        .max(1);
    let limit = if row.detail.is_empty() && edit.is_none() || columns.label >= room {
        room
    } else {
        room.min(columns.label.saturating_sub(DETAIL_GAP).max(1))
    };
    let min_head = match row.kind {
        Kind::Command(command) => {
            display_width(command.name) + 1 + usize::from(command.argument.is_some())
        }
        _ => 1,
    };
    let label = if !row.unavailable {
        truncate_cells(&row.label, limit)
    } else if limit < min_head + marker_width {
        truncate_cells(&format!("{}{marker}", row.label), room)
    } else {
        format!(
            "{}{marker}",
            truncate_cells(&row.label, limit - marker_width)
        )
    };
    let gap = columns
        .label
        .saturating_sub(display_width(&label))
        .max(DETAIL_GAP);
    let available = room.saturating_sub(display_width(&label));
    let (detail, caret) = match edit {
        Some(edit) if available > gap => {
            let (shown, column) = window(&edit.draft, edit.cursor, available - gap);
            (
                format!("{}{}", " ".repeat(gap), shown),
                Some(ROW_INDENT + status_width + display_width(&label) + gap + column),
            )
        }
        _ => (
            if row.detail.is_empty() || available <= gap {
                String::new()
            } else {
                truncate_cells(&format!("{}{}", " ".repeat(gap), row.detail), available)
            },
            None,
        ),
    };
    let painted = finish_row(row, selected, inner, key, status, label, detail, p);
    (painted, caret)
}

#[expect(
    clippy::too_many_arguments,
    reason = "each painted part keeps its own style; the caller assembles them"
)]
fn finish_row(
    row: &Row,
    selected: bool,
    inner: usize,
    key: String,
    status: &str,
    label: String,
    detail: String,
    p: &Palette,
) -> String {
    let used = ROW_INDENT
        + display_width(status)
        + display_width(&label)
        + display_width(&detail)
        + display_width(&key);
    let fill = " ".repeat(inner.saturating_sub(used));
    let part = |text: &str, fg: &str, bold: bool| {
        paint(
            text,
            Paint {
                fg: Some(fg),
                bg: selected.then_some(p.accent.as_str()),
                bold: bold && !row.unavailable,
                dim: selected && row.unavailable,
                ..Paint::default()
            },
        )
    };
    let (text, faint, keyed) = if selected {
        (
            &p.on_accent,
            &p.on_accent,
            if row.unavailable {
                &p.on_accent
            } else {
                &p.keybind
            },
        )
    } else if row.unavailable {
        (&p.faint, &p.faint, &p.faint)
    } else {
        (&p.text, &p.muted, &p.keybind)
    };
    format!(
        "{}{}{}{}{}",
        part(IDLE_MARKER, text, false),
        part(
            status,
            if row.active && !selected {
                &p.success
            } else {
                text
            },
            false
        ),
        part(&label, text, true),
        part(&format!("{detail}{fill}"), faint, false),
        part(&key, keyed, true),
    )
}

pub fn footer(count: &str, hint: &str, inner: usize, p: &Palette) -> String {
    let count = truncate_cells(count, inner);
    let rest = truncate_cells(
        &format!(" · {hint}"),
        inner.saturating_sub(display_width(&count)),
    );
    let mut out = fg(&count, &p.faint);
    if !rest.is_empty() {
        out.push_str(&fg(&rest, &p.muted));
    }
    out
}
