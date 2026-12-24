use std::cell::Cell;

use crate::ui::i18n::t;
use crate::ui::line_input::LineInput;
use crate::ui::render::panel::{
    CONTENT_PREFIX, bordered, follow_window, key_hints, strip_escapes, visible_width, wrap_words,
};
use crate::ui::rows::{Columns, Kind, Row, RowEdit, panel_row, panel_row_caret, title_plain};
use crate::ui::terminal::{KeyCode, KeyEvent, Modifiers};
use crate::ui::text::{display_width, truncate_cells};
use crate::ui::theme::Palette;
use crate::ui::theme::ansi::fg;

#[derive(Debug, Clone)]
pub struct Item {
    pub id: String,
    pub label: String,
    pub detail: String,
    pub search: String,
    pub heading: bool,
    pub sticky: bool,
    pub active: bool,
}

impl Item {
    pub fn new(id: impl Into<String>, label: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            detail: detail.into(),
            search: String::new(),
            heading: false,
            sticky: false,
            active: false,
        }
    }

    pub fn heading(label: impl Into<String>) -> Self {
        Self {
            id: String::new(),
            label: label.into(),
            detail: String::new(),
            search: String::new(),
            heading: true,
            sticky: false,
            active: false,
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Event {
    None,
    Close,
    Pick { id: String, label: String },
    Refresh,
}

enum Title {
    Fixed(&'static str),
    Set(String),
}

enum EmptyText {
    Fixed(&'static str),
    Set(String),
}

pub struct ListPanel {
    title: Title,
    hint: String,
    lead: Option<String>,
    confirmation: Option<(String, String, String)>,
    loading_text: &'static str,
    empty_text: EmptyText,
    no_match_text: &'static str,
    inline_detail: bool,
    section_headings: bool,
    all_rows: bool,
    filterable: bool,
    remote_filter: bool,
    wrap: bool,
    items: Vec<Item>,
    filter: LineInput,
    selected: usize,
    loading: bool,
    error: Option<String>,
    page: Cell<usize>,
    window: Cell<usize>,
    query_row: Cell<Option<usize>>,
    mouse_rows: std::cell::RefCell<Vec<(usize, std::ops::Range<usize>, String)>>,
    row_edit: std::cell::RefCell<Option<EditingRow>>,
    refreshable: bool,
    notes: Vec<String>,
}

struct EditingRow(String, RowEdit, Cell<Option<(usize, usize)>>);

impl ListPanel {
    pub fn new(
        title: &'static str,
        hint: impl Into<String>,
        loading_text: &'static str,
        empty_text: &'static str,
        no_match_text: &'static str,
        refreshable: bool,
    ) -> Self {
        Self {
            title: Title::Fixed(title),
            hint: hint.into(),
            lead: None,
            confirmation: None,
            loading_text,
            empty_text: EmptyText::Fixed(empty_text),
            no_match_text,
            inline_detail: false,
            section_headings: false,
            all_rows: false,
            filterable: true,
            remote_filter: false,
            wrap: false,
            items: Vec::new(),
            filter: LineInput::new(""),
            selected: 0,
            loading: true,
            error: None,
            page: Cell::new(6),
            window: Cell::new(0),
            query_row: Cell::new(Some(2)),
            mouse_rows: std::cell::RefCell::new(Vec::new()),
            row_edit: std::cell::RefCell::new(None),
            refreshable,
            notes: Vec::new(),
        }
    }

    pub fn with_inline_rows(mut self) -> Self {
        self.inline_detail = true;
        self.all_rows = true;
        self
    }

    pub fn with_lead(mut self, lead: impl Into<String>) -> Self {
        self.lead = Some(lead.into());
        self
    }

    pub fn with_section_headings(mut self) -> Self {
        self.section_headings = true;
        self
    }

    pub fn without_filter(mut self) -> Self {
        self.filterable = false;
        self
    }

    pub fn with_wrap(mut self) -> Self {
        self.wrap = true;
        self
    }

    pub fn set_hint(&mut self, hint: String) {
        self.hint = hint;
        self.confirmation = None;
    }

    pub fn set_confirmation(
        &mut self,
        question: impl Into<String>,
        confirm: impl Into<String>,
        cancel: impl Into<String>,
    ) {
        self.confirmation = Some((question.into(), confirm.into(), cancel.into()));
    }

    pub fn set_title(&mut self, title: impl Into<String>) {
        self.title = Title::Set(title.into());
    }

    pub fn set_empty_text(&mut self, empty_text: &'static str) {
        self.empty_text = EmptyText::Fixed(empty_text);
    }

    pub fn set_empty_message(&mut self, empty_text: impl Into<String>) {
        self.empty_text = EmptyText::Set(empty_text.into());
    }

    pub fn with_notes(mut self, notes: Vec<String>) -> Self {
        self.notes = notes;
        self
    }

    pub fn set_notes(&mut self, notes: Vec<String>) {
        self.notes = notes;
    }

    pub fn filter_is_empty(&self) -> bool {
        self.filter.is_empty()
    }

    pub fn query(&self) -> &str {
        self.filter.text()
    }

    pub fn remote_filter(&mut self, enabled: bool) {
        self.remote_filter = enabled;
    }

    pub fn near_end(&self) -> bool {
        !self.items.is_empty() && self.selected + 4 >= self.items.len()
    }

    pub fn at_first(&self) -> bool {
        self.selectable_count() > 0 && self.selected == 0
    }

    pub fn at_last(&self) -> bool {
        let count = self.selectable_count();
        count > 0 && self.selected + 1 >= count
    }

    fn selectable_count(&self) -> usize {
        self.shown().iter().filter(|item| !item.heading).count()
    }

    pub fn loading(&mut self) {
        self.loading = true;
        self.items.clear();
        self.selected = 0;
        self.window.set(0);
        self.error = None;
    }

    pub fn append_items(&mut self, items: Vec<Item>) {
        self.items.extend(items);
        self.error = None;
    }

    pub fn paste(&mut self, text: &str) {
        if self.filterable {
            self.filter.paste(text);
            self.selected = 0;
        }
    }

    pub fn selected_id(&self) -> Option<String> {
        self.selected_item().map(|item| item.id.clone())
    }

    pub fn selected_item(&self) -> Option<&Item> {
        self.shown()
            .into_iter()
            .filter(|i| !i.heading)
            .nth(self.selected)
    }

    pub fn mouse_item(&self, row: usize) -> Option<(std::ops::Range<usize>, String)> {
        if self.loading || self.error.is_some() || self.confirmation.is_some() {
            return None;
        }
        self.mouse_rows
            .borrow()
            .iter()
            .find(|(at, _, _)| *at == row)
            .map(|(_, cells, id)| (cells.clone(), id.clone()))
            .filter(|(_, id)| {
                self.shown()
                    .iter()
                    .any(|item| !item.heading && item.id == *id)
            })
    }

    pub fn select_mouse_item(&mut self, row: usize) -> bool {
        let Some((_, id)) = self.mouse_item(row) else {
            return false;
        };
        self.selected = self
            .shown()
            .into_iter()
            .filter(|item| !item.heading)
            .position(|item| item.id == id)
            .expect("the rendered item is still shown");
        true
    }

    pub fn set_items(&mut self, items: Result<Vec<Item>, String>, preselect: Option<&str>) {
        self.loading = false;
        match items {
            Ok(items) => {
                self.items = items;
                self.error = None;
            }
            Err(error) => self.error = Some(error),
        }
        if let Some(id) = preselect
            && let Some(at) = self
                .shown()
                .iter()
                .filter(|i| !i.heading)
                .position(|i| i.id == id)
        {
            self.selected = at;
        }
        let count = self.shown().iter().filter(|i| !i.heading).count();
        self.selected = self.selected.min(count.saturating_sub(1));
    }

    pub fn set_label(&mut self, id: &str, label: impl Into<String>) {
        if let Some(item) = self.items.iter_mut().find(|item| item.id == id) {
            item.label = label.into();
        }
    }

    pub fn set_detail(&mut self, id: &str, detail: impl Into<String>) {
        if let Some(item) = self.items.iter_mut().find(|item| item.id == id) {
            item.detail = detail.into();
        }
    }

    pub fn remove(&mut self, id: &str) {
        let Some(at) = self.items.iter().position(|item| item.id == id) else {
            return;
        };
        self.items.remove(at);
        let count = self.shown().iter().filter(|item| !item.heading).count();
        self.selected = self.selected.min(count.saturating_sub(1));
    }

    fn shown(&self) -> Vec<&Item> {
        let query = self.filter.text().trim().to_lowercase();
        self.items
            .iter()
            .filter(|item| {
                if self.remote_filter || query.is_empty() {
                    return true;
                }
                if item.sticky {
                    return true;
                }
                if item.heading {
                    return self.all_rows;
                }
                item.label.to_lowercase().contains(&query)
                    || item.search.to_lowercase().contains(&query)
            })
            .collect()
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Event {
        let ctrl = key.mods.contains(Modifiers::CTRL);
        let count = self.selectable_count();
        let page = self.page.get();
        match key.code {
            KeyCode::Esc => {
                if self.filter.is_empty() {
                    Event::Close
                } else {
                    self.filter.clear();
                    self.selected = 0;
                    Event::None
                }
            }
            KeyCode::Char('r') if ctrl && self.refreshable => {
                self.loading = true;
                Event::Refresh
            }
            KeyCode::Up | KeyCode::BackTab => {
                if self.selected > 0 {
                    self.selected -= 1;
                } else if self.wrap && count > 0 {
                    self.selected = count - 1;
                }
                Event::None
            }
            KeyCode::Down | KeyCode::Tab => {
                if self.selected + 1 < count {
                    self.selected += 1;
                } else if self.wrap && count > 0 {
                    self.selected = 0;
                }
                Event::None
            }
            KeyCode::Home => {
                self.selected = 0;
                Event::None
            }
            KeyCode::End => {
                self.selected = count.saturating_sub(1);
                Event::None
            }
            KeyCode::PageUp => {
                self.selected = self.selected.saturating_sub(page);
                Event::None
            }
            KeyCode::PageDown => {
                self.selected = (self.selected + page).min(count.saturating_sub(1));
                Event::None
            }
            KeyCode::Enter => self
                .shown()
                .into_iter()
                .filter(|i| !i.heading)
                .nth(self.selected)
                .map_or(Event::None, |item| Event::Pick {
                    id: item.id.clone(),
                    label: item.label.clone(),
                }),
            _ if self.filterable && self.filter.handle_key(key) => {
                self.selected = 0;
                Event::None
            }
            _ => Event::None,
        }
    }

    pub fn cursor(&self, width: usize) -> Option<(usize, usize)> {
        if let Some(EditingRow(_, _, caret)) = self.row_edit.borrow().as_ref()
            && let Some((row, column)) = caret.get()
        {
            return Some((row, column));
        }
        let inner = width.saturating_sub(4).max(1);
        let row = self.query_row.get()?;
        self.filterable
            .then(|| (row, 4 + self.filter.view(inner.saturating_sub(2)).1))
    }

    pub fn set_row_edit(&self, id: &str, edit: Option<RowEdit>) {
        *self.row_edit.borrow_mut() =
            edit.map(|edit| EditingRow(id.to_owned(), edit, Cell::new(None)));
    }

    pub fn render(&self, width: usize, rows: usize, p: &Palette) -> Vec<String> {
        self.render_with_footer(width, rows, p, &[])
    }

    pub fn render_with_footer(
        &self,
        width: usize,
        rows: usize,
        p: &Palette,
        footer: &[String],
    ) -> Vec<String> {
        self.render_list(width, rows, p, footer, false, None)
    }

    pub fn render_filled(
        &self,
        width: usize,
        rows: usize,
        p: &Palette,
        footer: &[String],
        focused_footer_row: Option<usize>,
    ) -> Vec<String> {
        self.render_list(width, rows, p, footer, true, focused_footer_row)
    }

    fn render_list(
        &self,
        width: usize,
        rows: usize,
        p: &Palette,
        footer: &[String],
        fill: bool,
        focused_footer_row: Option<usize>,
    ) -> Vec<String> {
        self.mouse_rows.borrow_mut().clear();
        if rows < 2 {
            self.query_row.set(None);
            self.page.set(0);
            return Vec::new();
        }
        let inner = width.saturating_sub(4).max(1);
        let shown = self.shown();
        let lead = self.lead.as_deref().map(|lead| title_plain(lead, inner, p));
        let hint = self.hint_text();
        let hint_above = hint_rows(&hint, width);
        let mut notes = Vec::new();
        for note in &self.notes {
            for line in wrap_words(note, inner.saturating_sub(6).max(1)) {
                let prefix = if notes.is_empty() { "Hint: " } else { "      " };
                notes.push(fg(
                    &truncate_cells(&format!("{prefix}{line}"), inner),
                    &p.muted,
                ));
            }
        }
        let list: Vec<Row> = shown
            .iter()
            .map(|item| Row {
                kind: if item.heading {
                    Kind::Heading
                } else {
                    Kind::Item
                },
                label: if self.inline_detail && !item.detail.is_empty() {
                    format!("{}  {}", item.label, item.detail)
                } else {
                    item.label.clone()
                },
                detail: if self.inline_detail {
                    String::new()
                } else {
                    item.detail.clone()
                },
                key: None,
                unavailable: false,
                active: item.active,
            })
            .collect();
        let columns = Columns::of(&list, inner);
        let selectable: Vec<usize> = list
            .iter()
            .enumerate()
            .filter(|(_, r)| r.selectable())
            .map(|(i, _)| i)
            .collect();
        let hint_count = hint_above.as_ref().map_or(0, Vec::len);
        let fitted = if fill {
            let mut parts = self.fit(rows, rows, notes.len(), 1, 0, lead.is_some());
            let trailing = parts.list + parts.footer;
            parts.footer = footer.len().min(trailing.saturating_sub(1));
            let available = trailing - parts.footer;
            parts.hint_above = hint_count > 0 && hint_count < available;
            parts.list = available - if parts.hint_above { hint_count } else { 0 };
            parts
        } else {
            let list_total = if selectable.is_empty() {
                shown.iter().filter(|item| item.sticky).count().max(1)
            } else {
                list.len()
            };
            self.fit(
                rows,
                list_total,
                notes.len(),
                footer.len(),
                hint_count,
                lead.is_some(),
            )
        };
        self.query_row.set(match (self.filterable, fitted.query) {
            (true, true) => Some(1 + usize::from(fitted.lead) + usize::from(fitted.above)),
            _ => None,
        });
        self.page.set(fitted.list);
        let mut content = Vec::new();
        if fitted.lead
            && let Some(lead) = lead
        {
            content.push(lead);
        }
        if self.filterable {
            if fitted.above {
                content.push(String::new());
            }
            if fitted.query {
                content.push(format!("> {}", self.filter.view(inner.saturating_sub(2)).0));
            }
            if fitted.below {
                content.push(String::new());
            }
        }
        let list_start = content.len();
        if selectable.is_empty() {
            if fitted.list > 0 {
                let sticky: Vec<&Item> = shown.iter().filter(|item| item.sticky).copied().collect();
                if sticky.is_empty() {
                    let text = if self.loading {
                        t(self.loading_text)
                    } else if let Some(error) = &self.error {
                        error.as_str()
                    } else if self.filter.is_empty() {
                        match &self.empty_text {
                            EmptyText::Fixed(text) => t(text),
                            EmptyText::Set(text) => text.as_str(),
                        }
                    } else {
                        t(self.no_match_text)
                    };
                    content.push(fg(&truncate_cells(text, inner), &p.muted));
                } else {
                    for item in sticky.into_iter().take(fitted.list) {
                        content.push(fg(&truncate_cells(&item.label, inner), &p.muted));
                    }
                }
            }
        } else if fitted.list > 0 {
            let current_at = selectable[self.selected.min(selectable.len() - 1)];
            let start = follow_window(self.window.get(), current_at, fitted.list, list.len());
            self.window.set(start);
            let edit = self.row_edit.borrow();
            let editing = edit
                .as_ref()
                .map(|EditingRow(id, edit, caret)| (id, edit, caret));
            if let Some((_, _, caret)) = editing {
                caret.set(None);
            }
            for (offset, row) in list.iter().skip(start).take(fitted.list).enumerate() {
                if matches!(row.kind, Kind::Heading) && self.section_headings {
                    content.push(title_plain(&row.label, inner, p));
                } else if matches!(row.kind, Kind::Heading) {
                    content.push(fg(
                        &truncate_cells(&format!("  {}", row.label), inner),
                        &p.muted,
                    ));
                } else {
                    let is_edit = editing.is_some_and(|(id, _, _)| *id == shown[start + offset].id);
                    let is_selected = start + offset == current_at;
                    let (drawn, caret) = if is_edit {
                        let (_, edit, _) = editing.expect("checked");
                        panel_row_caret(row, Some(edit), is_selected, inner, columns, p)
                    } else {
                        (panel_row(row, is_selected, inner, columns, p), None)
                    };
                    if let (Some((_, _, cell)), Some(column)) = (editing, caret) {
                        cell.set(Some((content.len() + 1, column + 1)));
                    }
                    if editing.is_none() {
                        let plain = strip_escapes(&drawn);
                        let origin = display_width(CONTENT_PREFIX);
                        let first =
                            origin + display_width(&plain) - display_width(plain.trim_start());
                        let end = origin + display_width(plain.trim_end());
                        self.mouse_rows.borrow_mut().push((
                            content.len() + 1,
                            first..end,
                            shown[start + offset].id.clone(),
                        ));
                    }
                    content.push(drawn);
                }
            }
        }
        if fill {
            content.resize(list_start + fitted.list, String::new());
        }
        if fitted.notes > 0 {
            content.push(String::new());
            content.extend(notes.into_iter().take(fitted.notes));
        }
        let footer_end =
            focused_footer_row.map_or(footer.len(), |row| footer.len().min(row + fitted.footer));
        content.extend_from_slice(&footer[footer_end - fitted.footer..footer_end]);
        if fitted.hint_above
            && let Some(hint) = &hint_above
        {
            content.extend(hint.iter().map(|row| key_hints(row, p)));
        }
        let bottom_hint = if fitted.hint_above {
            None
        } else {
            Some(key_hints(&self.short_hint(&hint, width), p))
        };
        let title = match &self.title {
            Title::Fixed(text) => t(text),
            Title::Set(text) => text.as_str(),
        };
        bordered(
            &content,
            width,
            None,
            &p.border,
            Some(&title_plain(title, inner, p)),
            bottom_hint.as_deref(),
        )
    }

    fn hint_text(&self) -> String {
        match &self.confirmation {
            Some((question, confirm, cancel)) => format!("{question} {confirm} · {cancel}"),
            None => self.hint.clone(),
        }
    }

    fn short_hint(&self, hint: &str, width: usize) -> String {
        match &self.confirmation {
            Some((question, confirm, cancel)) => {
                shorten_confirmation(question, confirm, cancel, width)
            }
            None => shorten_hint(hint, width),
        }
    }

    fn fit(
        &self,
        rows: usize,
        list_total: usize,
        notes: usize,
        footer: usize,
        hint_above: usize,
        lead: bool,
    ) -> Fitted {
        let filterable = self.filterable;
        let page = |parts: &Fitted| {
            let fixed = 2
                + usize::from(parts.lead)
                + usize::from(parts.above)
                + usize::from(parts.below)
                + usize::from(parts.query)
                + if parts.notes > 0 { parts.notes + 1 } else { 0 }
                + parts.footer
                + if parts.hint_above { hint_above } else { 0 };
            rows.checked_sub(fixed)
                .map(|left| left.min(list_total))
                .unwrap_or(0)
        };
        let mut parts = Fitted {
            lead,
            above: filterable,
            below: filterable,
            query: filterable,
            notes,
            footer,
            hint_above: hint_above > 0,
            list: 0,
        };
        while parts.notes > 0 && page(&parts) < list_total.min(3) {
            parts.notes -= 1;
        }
        parts.list = page(&parts);
        if parts.list > 0 {
            return parts;
        }
        parts.notes = 0;
        parts.list = page(&parts);
        if parts.list > 0 {
            return parts;
        }
        parts.below = false;
        parts.list = page(&parts);
        if parts.list > 0 {
            return parts;
        }
        parts.above = false;
        parts.list = page(&parts);
        if parts.list > 0 {
            return parts;
        }
        parts.lead = false;
        parts.list = page(&parts);
        if parts.list > 0 {
            return parts;
        }
        while parts.footer > 0 {
            parts.footer -= 1;
            parts.list = page(&parts);
            if parts.list > 0 {
                return parts;
            }
        }
        parts.hint_above = false;
        parts.list = page(&parts);
        if parts.list > 0 {
            return parts;
        }
        parts.query = false;
        parts.list = page(&parts);
        parts
    }
}

struct Fitted {
    lead: bool,
    above: bool,
    below: bool,
    query: bool,
    notes: usize,
    footer: usize,
    hint_above: bool,
    list: usize,
}

fn hint_rows(hint: &str, width: usize) -> Option<Vec<String>> {
    if visible_width(hint) + 6 <= width {
        return None;
    }
    let room = width.saturating_sub(4).max(1);
    let mut rows: Vec<String> = Vec::new();
    for part in hint.split(" · ") {
        let mut lines = wrapped_part(part, room).into_iter();
        let first = lines.next().unwrap_or_default();
        match rows.last_mut() {
            Some(row) if visible_width(row) + 3 + visible_width(&first) <= room => {
                row.push_str(" · ");
                row.push_str(&first);
            }
            _ => rows.push(first),
        }
        rows.extend(lines);
    }
    Some(rows)
}

fn wrapped_part(part: &str, room: usize) -> Vec<String> {
    let words: Vec<&str> = part.split(' ').collect();
    if visible_width(part) <= room || words.len() < 3 {
        return wrap_words(part, room);
    }
    let split = words.len() - 2;
    let mut rows = wrap_words(&words[..split].join(" "), room);
    let last = words[split..].join(" ");
    match rows.last_mut() {
        Some(row) if visible_width(row) + 1 + visible_width(&last) <= room => {
            row.push(' ');
            row.push_str(&last);
        }
        _ => rows.push(last),
    }
    rows
}

fn shorten_hint(hint: &str, width: usize) -> String {
    let room = width.saturating_sub(6).max(1);
    if visible_width(hint) <= room {
        return hint.to_owned();
    }
    let parts: Vec<&str> = hint.split(" · ").collect();
    let closing = parts[parts.len() - 1];
    for kept in (0..parts.len() - 1).rev() {
        let text = parts[..kept]
            .iter()
            .copied()
            .chain(std::iter::once(closing))
            .collect::<Vec<_>>()
            .join(" · ");
        if visible_width(&text) <= room {
            return text;
        }
    }
    truncate_cells(closing, room)
}

fn shorten_confirmation(question: &str, confirm: &str, cancel: &str, width: usize) -> String {
    let room = width.saturating_sub(6).max(1);
    let keys = format!("{confirm} · {cancel}");
    let full = format!("{question} {keys}");
    if visible_width(&full) <= room {
        return full;
    }
    let keyed = visible_width(&keys) + 1;
    if room > keyed {
        let question = truncate_cells(question, room - keyed);
        return format!("{question} {keys}");
    }
    if visible_width(&keys) <= room {
        return keys;
    }
    if visible_width(confirm) <= room {
        return confirm.to_owned();
    }
    truncate_cells(confirm, room)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn three_rows() -> ListPanel {
        let mut panel = ListPanel::new("T", "h", "loading", "empty", "none", false);
        panel.set_items(
            Ok(vec![
                Item::new("a", "alpha", ""),
                Item::new("b", "beta", ""),
                Item::new("c", "custom", ""),
            ]),
            None,
        );
        panel
    }

    fn palette() -> Palette {
        use crate::ui::theme::{Appearance, ColorMode, Theme};
        Theme::system(ColorMode::TrueColor, Appearance::Dark, None).palette
    }

    #[test]
    fn a_list_panel_draws_within_its_row_budget() {
        let question = "Remove a job whose name is a long one?";
        let confirm = "Enter confirm";
        let cancel = "Esc cancel";
        let confirming = || {
            let mut panel = three_rows();
            panel.set_confirmation(question, confirm, cancel);
            panel
        };
        let mut hinted = three_rows();
        hinted.set_hint("Enter open · Ctrl+R refresh · Ctrl+F filter · Esc close".to_owned());
        let configurations = [
            ("plain", three_rows().without_filter(), Vec::new()),
            ("filterable", three_rows(), Vec::new()),
            ("lead", three_rows().with_lead("Section"), Vec::new()),
            (
                "notes",
                three_rows().with_notes(vec![
                    "A note that takes its lines from the list beside it.".to_owned(),
                ]),
                Vec::new(),
            ),
            ("hint above the border", hinted, Vec::new()),
            (
                "footer",
                three_rows(),
                vec![
                    "first footer line".to_owned(),
                    "second footer line".to_owned(),
                ],
            ),
            ("confirmation", confirming(), Vec::new()),
        ];
        for (name, panel, footer) in configurations {
            for width in [20, 40, 80] {
                for budget in 0..=8 {
                    let rows = panel.render_with_footer(width, budget, &palette(), &footer);
                    assert!(
                        rows.len() <= budget,
                        "{name} at {width}x{budget}: {} rows drawn: {rows:#?}",
                        rows.len()
                    );
                    assert_eq!(
                        rows.is_empty(),
                        budget < 2,
                        "{name} at {width}x{budget}: {rows:#?}"
                    );
                }
            }
        }
        let full = format!("{question} {confirm} · {cancel}");
        let panel = confirming();
        for width in 20..=80 {
            for budget in 2..=30 {
                let rows = panel.render(width, budget, &palette());
                let text = crate::ui::render::panel::strip_escapes(&rows.join("\n"));
                assert!(
                    text.contains(confirm),
                    "confirmation at {width}x{budget}: the confirm key: {text}"
                );
                if visible_width(&full) + 6 <= width {
                    assert!(
                        text.contains(question),
                        "confirmation at {width}x{budget}: the whole question: {text}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_hint_part_wider_than_a_row_wraps_whole() {
        let name = "a job whose name is exactly sixty cells long to wrap a hint!";
        let hint = format!("Remove {name}? Enter confirm · Esc cancel");
        let rows = hint_rows(&hint, 80).unwrap();
        assert!(rows.iter().all(|row| visible_width(row) <= 76), "{rows:?}");
        assert!(
            rows.iter().any(|row| row.contains("Enter confirm")),
            "{rows:?}"
        );
        assert!(
            rows.iter().any(|row| row.contains("Esc cancel")),
            "{rows:?}"
        );
        assert!(!rows.iter().any(|row| row.contains('…')), "{rows:?}");
    }

    #[test]
    fn the_filter_edits_like_a_line_and_takes_pastes() {
        let mut panel = three_rows();
        let key = |code| KeyEvent::new(code, Modifiers::NONE);
        panel.handle_key(key(KeyCode::Down));
        for c in "cus".chars() {
            assert_eq!(panel.handle_key(key(KeyCode::Char(c))), Event::None);
        }
        assert_eq!(panel.selected, 0);
        assert_eq!(panel.shown().len(), 1);
        assert_eq!(panel.cursor(40), Some((2, 7)));
        for _ in 0..3 {
            panel.handle_key(key(KeyCode::Left));
        }
        assert_eq!(panel.cursor(40), Some((2, 4)));
        panel.handle_key(key(KeyCode::Delete));
        assert_eq!(panel.filter.text(), "us");
        panel.paste("t\nom");
        assert_eq!(panel.filter.text(), "t omus");
        assert!(
            panel
                .render(
                    40,
                    10,
                    &crate::ui::theme::palette::terminal_palette(
                        crate::ui::theme::ColorMode::TrueColor,
                        crate::ui::theme::Appearance::Dark,
                    )
                )
                .join("\n")
                .contains("> t omus")
        );
        assert_eq!(panel.handle_key(key(KeyCode::Esc)), Event::None);
        assert!(panel.filter_is_empty());
        assert_eq!(panel.shown().len(), 3);
        assert_eq!(panel.handle_key(key(KeyCode::Esc)), Event::Close);
        let mut plain = three_rows().without_filter();
        assert_eq!(plain.handle_key(key(KeyCode::Char('x'))), Event::None);
        assert!(plain.filter_is_empty());
        assert_eq!(plain.cursor(40), None);
    }
}
