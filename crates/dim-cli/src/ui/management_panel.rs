use std::cell::Cell;

use crate::commands::management;
use crate::model::session::{
    ActionKind, Area, EntryState, ManagementAction, ManagementDetail, ManagementEntry,
    ManagementRefusal, ManagementReply, ManagementRequest, ManagementResult, ManagementView,
    RemoveVerb,
};
use crate::sanitize::{safe, safe_line};
use crate::ui::i18n::{t, tf};
use crate::ui::list_panel::{Event, Item, ListPanel};
use crate::ui::prompts::{Effect, WriteTarget};
use crate::ui::render::panel::{bordered, key_hints, wrap_words};
use crate::ui::rows::title_plain;
use crate::ui::terminal::{KeyCode, KeyEvent, Modifiers};
use crate::ui::theme::Palette;
use crate::ui::theme::ansi::fg;

pub struct ManagementPanel {
    area: Area,
    list: ListPanel,
    view: Option<ManagementView>,
    confirming: Option<Confirming>,
    detail: Option<ShownDetail>,
    busy: bool,
    message: Option<Result<String, String>>,
    opening: Option<String>,
    read_error: Option<String>,
    creating: bool,
    effect: Option<Effect>,
}

struct Confirming {
    id: String,
    source: Option<String>,
    label: String,
    verb: RemoveVerb,
}

struct ShownDetail {
    title: String,
    lines: Vec<String>,
    top: Cell<usize>,
    page: Cell<usize>,
}

impl ShownDetail {
    fn new(detail: ManagementDetail) -> Self {
        Self {
            title: detail.title,
            lines: detail.lines,
            top: Cell::new(0),
            page: Cell::new(6),
        }
    }
}

impl ManagementPanel {
    pub fn new(area: Area, opening: Option<String>) -> Self {
        let title = title(&area);
        let initial_hint = hint(&area, &[]);
        Self {
            area,
            list: ListPanel::new(
                title,
                initial_hint,
                "Loading...",
                "No entries.",
                "No matching entry.",
                false,
            ),
            view: None,
            confirming: None,
            detail: None,
            busy: true,
            message: None,
            opening,
            read_error: None,
            creating: false,
            effect: None,
        }
    }

    pub fn opening_create(area: Area) -> Self {
        let mut panel = Self::new(area, None);
        panel.creating = true;
        panel
    }

    pub fn set_result(&mut self, reply: &ManagementReply) {
        if reply.request.area != self.area {
            return;
        }
        self.busy = false;
        self.confirming = None;
        self.read_error = None;
        let opening = self.view.is_none();
        let creating = std::mem::take(&mut self.creating);
        match &reply.result {
            ManagementResult::View { view, note } => {
                let view = &**view;
                let name = entry_name(Some(view), self.view.as_ref(), &reply.request.action);
                self.message = match (&reply.request.action, self.view.is_some()) {
                    (ManagementAction::List, false) => None,
                    (ManagementAction::List, true) => Some(Ok(t("Reloaded.").to_owned())),
                    (action, _) => Some(Ok(match note {
                        Some(note) => note.clone(),
                        None => management::applied_line(action, name.as_deref()),
                    })),
                };
                self.set_view(view.clone());
                if creating && opening {
                    self.open_create();
                }
            }
            ManagementResult::Detail(detail) => {
                self.detail = Some(ShownDetail::new(detail.clone()));
                self.message = None;
            }
            ManagementResult::Applied { note, read_error } => {
                let name = entry_name(self.view.as_ref(), None, &reply.request.action);
                self.message = Some(Ok(note.clone().unwrap_or_else(|| {
                    management::applied_line(&reply.request.action, name.as_deref())
                })));
                self.lost_view(read_error);
            }
            ManagementResult::Refused(ManagementRefusal::Refused(error)) => {
                self.message = Some(Err(error.clone()));
                if self.view.is_none() {
                    self.list.set_items(Err(error.clone()), None);
                }
            }
            ManagementResult::Refused(ManagementRefusal::Conflict { message, view }) => {
                self.message = Some(Err(message.clone()));
                match view {
                    Ok(view) => self.set_view((**view).clone()),
                    Err(error) => self.lost_view(error),
                }
            }
        }
        self.refresh_hint();
    }

    fn open_create(&mut self) {
        if !self.offers(ActionKind::Add) {
            self.message = Some(Err(crate::commands::management::unsupported(
                &self.area,
                Some(ActionKind::Add),
            )));
            return;
        }
        let effect = self.add();
        if matches!(effect, Effect::EditManagement { .. }) {
            self.effect = Some(effect);
        }
    }

    pub fn take_effect(&mut self) -> Option<Effect> {
        self.effect.take()
    }

    fn lost_view(&mut self, error: &str) {
        self.view = None;
        self.read_error = Some(error.to_owned());
        self.list.loading();
    }

    fn set_view(&mut self, view: ManagementView) {
        if let Some(title) = &view.title {
            self.list.set_title(safe(title));
        }
        let items = items(&view);
        let selected = self.list.selected_id();
        self.list.set_items(Ok(items), selected.as_deref());
        self.view = Some(view);
        self.refresh_hint();
    }

    pub fn paste(&mut self, text: &str) {
        self.list.paste(text);
        self.refresh_hint();
    }

    fn entry(&self, key: &str) -> Option<&ManagementEntry> {
        self.view
            .as_ref()?
            .groups
            .iter()
            .flat_map(|group| &group.entries)
            .find(|entry| row_key(entry) == key)
    }

    fn entry_at(&self, id: &str, source: Option<&str>) -> Option<&ManagementEntry> {
        self.view
            .as_ref()?
            .groups
            .iter()
            .flat_map(|group| &group.entries)
            .find(|entry| entry.id == id && entry.source.as_deref() == source)
    }

    pub fn label_of(&self, action: &ManagementAction) -> Option<String> {
        entry_name(self.view.as_ref(), None, action)
    }

    pub fn area(&self) -> &Area {
        &self.area
    }

    fn selected(&self) -> Option<&ManagementEntry> {
        self.entry(&self.list.selected_id()?)
    }

    fn offers(&self, kind: ActionKind) -> bool {
        self.view
            .as_ref()
            .is_some_and(|view| view.actions.contains(&kind))
            || self
                .selected()
                .is_some_and(|entry| entry.actions.contains(&kind))
    }

    fn entry_offers(&self, kind: ActionKind) -> bool {
        self.selected()
            .is_some_and(|entry| entry.actions.contains(&kind))
    }

    fn refresh_hint(&mut self) {
        if let Some(confirming) = &self.confirming {
            let label = safe_line(&confirming.label);
            let question = match confirming.verb {
                RemoveVerb::Remove => "Remove {name}?",
                RemoveVerb::Reset => "Reset {name}?",
            };
            self.list.set_confirmation(
                tf(question, &[("name", &label)]),
                t("Enter confirm").to_owned(),
                t("Esc cancel").to_owned(),
            );
            return;
        }
        if self.detail.is_some() {
            self.list.set_hint(t("↑↓ scroll · Esc back").to_owned());
            return;
        }
        let mut kinds = match &self.view {
            Some(view) => view.actions.clone(),
            None => vec![ActionKind::Reload],
        };
        if let Some(entry) = self.selected() {
            kinds.extend(entry.actions.iter().copied());
        }
        self.list.set_hint(hint(&self.area, &kinds));
    }

    pub fn saving(&mut self) {
        self.busy = true;
        self.message = Some(Ok(t("Working...").to_owned()));
        self.read_error = None;
    }

    pub fn failed(&mut self, error: String) {
        self.busy = false;
        self.message = Some(Err(error));
    }

    pub fn document(&self, target: &WriteTarget) -> Option<&serde_json::Value> {
        match target {
            WriteTarget::Create => self.view.as_ref()?.create.as_ref(),
            WriteTarget::Area { .. } => self.view.as_ref()?.document.as_ref(),
            WriteTarget::Entry { id, source, .. } => self
                .entry_at(id, source.as_deref())?
                .document
                .as_ref()
                .map(|document| &document.document),
            WriteTarget::Run { .. } => None,
        }
    }

    pub fn unchanged(&mut self) {
        self.busy = false;
        self.message = Some(Ok(t("No change.").to_owned()));
    }

    pub fn kept(&mut self, area: &Area, path: &str) {
        if area != &self.area {
            return;
        }
        self.keep_text(path, &[]);
    }

    pub fn conflicted(&mut self, area: &Area, creating: bool, path: &str) {
        if area != &self.area {
            return;
        }
        let next = if creating {
            t("Your next add reopens your text.")
        } else {
            t("Your next edit opens the current document.")
        };
        self.keep_text(path, &[next]);
    }

    fn keep_text(&mut self, path: &str, sentences: &[&str]) {
        let kept = tf("Your text is kept in {path}.", &[("path", path)]);
        let mut tail = sentences.join(" ");
        if !tail.is_empty() {
            tail.push(' ');
        }
        tail.push_str(&kept);
        self.message = Some(match self.message.take() {
            Some(Err(error)) => Err(format!("{error} {tail}")),
            _ => Err(tail),
        });
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Effect {
        self.opening = None;
        if self.detail.is_some() {
            return self.detail_key(key);
        }
        if let Some(confirming) = self.confirming.take() {
            self.refresh_hint();
            if key.code != KeyCode::Enter {
                return Effect::None;
            }
            self.busy = true;
            return Effect::Management(ManagementRequest {
                area: self.area.clone(),
                action: ManagementAction::Remove {
                    id: confirming.id,
                    source: confirming.source,
                },
            });
        }
        if key.code == KeyCode::Esc {
            return match self.list.handle_key(key) {
                Event::Close => Effect::Close,
                _ => {
                    self.refresh_hint();
                    Effect::None
                }
            };
        }
        if self.busy {
            return Effect::None;
        }
        if key.code == KeyCode::Char('r') && key.mods.contains(Modifiers::CTRL) {
            let action = if self.view.is_some() {
                if !self.offers(ActionKind::Reload) {
                    return Effect::None;
                }
                ManagementAction::Reload
            } else {
                ManagementAction::List
            };
            self.busy = true;
            return Effect::Management(ManagementRequest {
                area: self.area.clone(),
                action,
            });
        }
        if key.code == KeyCode::Char('e') && key.mods.contains(Modifiers::CTRL) {
            return self.edit();
        }
        if key.code == KeyCode::Char('n') && key.mods.contains(Modifiers::CTRL) {
            return self.add();
        }
        if key.code == KeyCode::Char('x') && key.mods.contains(Modifiers::CTRL) {
            return self.remove();
        }
        if key.code == KeyCode::Char('t') && key.mods.contains(Modifiers::CTRL) {
            return self.run();
        }
        let key = if self.area == Area::Skills {
            match key.code {
                KeyCode::Enter => {
                    return self
                        .selected()
                        .filter(|e| e.actions.contains(&ActionKind::UseSkill))
                        .map_or(Effect::None, |e| Effect::UseSkill(e.label.clone()));
                }
                KeyCode::Tab => KeyEvent::new(KeyCode::Enter, key.mods),
                _ => key,
            }
        } else if key.code == KeyCode::Tab {
            if !self.entry_offers(ActionKind::Inspect) {
                return Effect::None;
            }
            return self.send_entry(ActionKind::Inspect, |entry| ManagementAction::Inspect {
                id: entry.id.clone(),
                source: entry.source.clone(),
            });
        } else if matches!(key.code, KeyCode::Char(' ')) {
            KeyEvent::new(KeyCode::Enter, key.mods)
        } else {
            key
        };
        let event = self.list.handle_key(key);
        self.refresh_hint();
        let Event::Pick { id: key, .. } = event else {
            return Effect::None;
        };
        let Some(entry) = self.entry(&key) else {
            return Effect::None;
        };
        if !entry.actions.contains(&ActionKind::Toggle) {
            return Effect::None;
        }
        let Some(enabled) = entry.enabled else {
            return Effect::None;
        };
        let request = ManagementRequest {
            area: self.area.clone(),
            action: ManagementAction::Toggle {
                id: entry.id.clone(),
                source: entry.source.clone(),
                enabled: !enabled,
            },
        };
        self.busy = true;
        Effect::Management(request)
    }

    fn detail_key(&mut self, key: KeyEvent) -> Effect {
        let Some(detail) = &self.detail else {
            return Effect::None;
        };
        let page = detail.page.get().max(1);
        let top = match key.code {
            KeyCode::Esc => {
                self.detail = None;
                self.refresh_hint();
                return Effect::None;
            }
            KeyCode::Up => detail.top.get().saturating_sub(1),
            KeyCode::Down => detail.top.get().saturating_add(1),
            KeyCode::PageUp => detail.top.get().saturating_sub(page),
            KeyCode::PageDown => detail.top.get().saturating_add(page),
            _ => return Effect::None,
        };
        detail.top.set(top);
        Effect::None
    }

    fn run(&mut self) -> Effect {
        let Some(entry) = self.selected() else {
            return Effect::None;
        };
        if !entry.actions.contains(&ActionKind::Run) {
            return Effect::None;
        }
        let id = entry.id.clone();
        let source = entry.source.clone();
        let document = entry.run.clone();
        match document {
            Some(document) => self.open_editor(
                WriteTarget::Run {
                    id,
                    source: source.clone(),
                },
                &document,
            ),
            None => {
                self.busy = true;
                Effect::Management(ManagementRequest {
                    area: self.area.clone(),
                    action: ManagementAction::Run {
                        id,
                        source,
                        document: None,
                        seed: None,
                    },
                })
            }
        }
    }

    fn send_entry(
        &mut self,
        kind: ActionKind,
        action: impl FnOnce(&ManagementEntry) -> ManagementAction,
    ) -> Effect {
        let Some(entry) = self.selected() else {
            return Effect::None;
        };
        if !entry.actions.contains(&kind) {
            return Effect::None;
        }
        let request = ManagementRequest {
            area: self.area.clone(),
            action: action(entry),
        };
        self.busy = true;
        Effect::Management(request)
    }

    fn remove(&mut self) -> Effect {
        let Some(entry) = self.selected() else {
            return Effect::None;
        };
        if !entry.actions.contains(&ActionKind::Remove) {
            return Effect::None;
        }
        self.confirming = Some(Confirming {
            id: entry.id.clone(),
            source: entry.source.clone(),
            label: entry.label.clone(),
            verb: entry.remove_verb,
        });
        self.refresh_hint();
        Effect::None
    }

    fn add(&mut self) -> Effect {
        if !self.offers(ActionKind::Add) {
            return Effect::None;
        }
        let Some(document) = self.view.as_ref().and_then(|view| view.create.clone()) else {
            return Effect::None;
        };
        self.open_editor(WriteTarget::Create, &document)
    }

    fn edit(&mut self) -> Effect {
        if !self.offers(ActionKind::Edit) {
            return Effect::None;
        }
        let entry = self.selected().and_then(|entry| {
            let document = entry.document.as_ref()?;
            Some((
                WriteTarget::Entry {
                    id: entry.id.clone(),
                    source: entry.source.clone(),
                    revision: document.revision.clone(),
                },
                document.document.clone(),
            ))
        });
        let (target, document) = match entry {
            Some(found) => found,
            None => {
                let area = self
                    .view
                    .as_ref()
                    .and_then(|view| Some((view.revision.clone()?, view.document.clone()?)));
                match area {
                    Some((revision, document)) => (WriteTarget::Area { revision }, document),
                    None => return Effect::None,
                }
            }
        };
        self.open_editor(target, &document)
    }

    fn open_editor(&mut self, target: WriteTarget, document: &serde_json::Value) -> Effect {
        let Ok(json) = serde_json::to_string_pretty(document) else {
            return Effect::None;
        };
        self.busy = true;
        let seed = matches!(target, WriteTarget::Run { .. }).then(|| document.clone());
        Effect::EditManagement {
            area: self.area.clone(),
            target,
            text: format!("{json}\n"),
            seed,
        }
    }

    pub fn render(&self, width: usize, rows: usize, p: &Palette) -> Vec<String> {
        if let Some(detail) = &self.detail {
            return render_detail(detail, width, rows, p);
        }
        let inner = width.saturating_sub(4).max(1);
        let mut footer = Vec::new();
        if self.area != Area::Skills
            && let Some(entry) = self.selected()
        {
            for line in &entry.detail {
                for row in wrap_words(&safe(line), inner.saturating_sub(2).max(1)) {
                    footer.push(format!("  {}", fg(&row, &p.muted)));
                }
            }
        }
        if let Some(opening) = &self.opening {
            for row in wrap_words(&safe(opening), inner) {
                footer.push(fg(&row, &p.muted));
            }
        }
        if let Some(message) = &self.message {
            let (text, color) = match message {
                Ok(text) => (safe(text), &p.success),
                Err(text) => (safe(text), &p.danger),
            };
            for row in wrap_words(&text, inner) {
                footer.push(fg(&row, color));
            }
        }
        if let Some(error) = &self.read_error {
            for row in wrap_words(&safe(error), inner) {
                footer.push(fg(&row, &p.danger));
            }
        }
        if !footer.is_empty() {
            footer.insert(0, String::new());
        }
        self.list.render_with_footer(width, rows, p, &footer)
    }
}

fn render_detail(detail: &ShownDetail, width: usize, rows: usize, p: &Palette) -> Vec<String> {
    let inner = width.saturating_sub(4).max(1);
    let mut lines = Vec::new();
    for line in &detail.lines {
        lines.extend(wrap_words(&safe(line), inner));
    }
    let page = rows.saturating_sub(2).max(1);
    detail.page.set(page);
    let start = detail.top.get().min(lines.len().saturating_sub(page));
    detail.top.set(start);
    let body: Vec<String> = lines
        .into_iter()
        .skip(start)
        .take(page)
        .map(|line| fg(&line, &p.text))
        .collect();
    bordered(
        &body,
        width,
        Some(rows),
        &p.border,
        Some(&title_plain(&safe_line(&detail.title), inner, p)),
        Some(&key_hints(t("↑↓ scroll · Esc back"), p)),
    )
}

pub fn reloaded(area: &Area, view: &ManagementView) -> String {
    let entries: Vec<&ManagementEntry> = view
        .groups
        .iter()
        .flat_map(|group| &group.entries)
        .collect();
    let count = entries.len().to_string();
    let size = if entries.iter().any(|entry| entry.enabled.is_some()) {
        let disabled = entries
            .iter()
            .filter(|entry| entry.enabled == Some(false))
            .count();
        tf(
            "Reloaded {area}: {entries} entries, {disabled} disabled.",
            &[
                ("area", t(title(area))),
                ("entries", &count),
                ("disabled", &disabled.to_string()),
            ],
        )
    } else {
        tf(
            "Reloaded {area}: {entries} entries.",
            &[("area", t(title(area))), ("entries", &count)],
        )
    };
    let mut lines = vec![size];
    lines.extend(view.issues.iter().map(|issue| format!("  {issue}")));
    lines.join("\n")
}

fn title(area: &Area) -> &'static str {
    match area {
        Area::Skills => "Skills",
        Area::Hooks => "Hooks",
        Area::Mcp => "MCP",
        Area::Scheduled => "Scheduler",
        Area::Models { .. } => "Models",
        Area::Workflow => "Workflow",
        Area::Permissions => "Command rules",
        Area::WorkspaceGrants => "Workspace grants",
    }
}

fn label(area: &Area, kind: ActionKind) -> &'static str {
    match kind {
        ActionKind::UseSkill => "Enter use",
        ActionKind::Toggle if *area == Area::Skills => "Tab toggle",
        ActionKind::Toggle => "Enter toggle",
        ActionKind::Edit => "Ctrl+E edit",
        ActionKind::Reload => "Ctrl+R reload",
        ActionKind::Add => "Ctrl+N add",
        ActionKind::Remove => "Ctrl+X remove",
        ActionKind::Run if matches!(area, Area::Mcp) => "Ctrl+T test",
        ActionKind::Run => "Ctrl+T run",
        ActionKind::Inspect => "Tab inspect",
    }
}

fn hint(area: &Area, kinds: &[ActionKind]) -> String {
    let mut parts: Vec<&str> = [
        ActionKind::UseSkill,
        ActionKind::Toggle,
        ActionKind::Edit,
        ActionKind::Reload,
        ActionKind::Add,
        ActionKind::Remove,
        ActionKind::Run,
        ActionKind::Inspect,
    ]
    .into_iter()
    .filter(|kind| kinds.contains(kind))
    .map(|kind| label(area, kind))
    .collect();
    parts.push("Esc close");
    parts.join(" · ")
}

fn row_key(entry: &ManagementEntry) -> String {
    match &entry.source {
        Some(source) => format!("{source}\u{1f}{}", entry.id),
        None => entry.id.clone(),
    }
}

fn items(view: &ManagementView) -> Vec<Item> {
    let mut items = Vec::new();
    for group in &view.groups {
        items.push(Item::heading(safe_line(&group.heading)));
        for entry in &group.entries {
            let mut item = Item::new(
                row_key(entry),
                safe_line(&entry.label),
                safe_line(&states(entry).join("  ")),
            );
            item.search = match &entry.source {
                Some(source) => format!("{} {} {}", entry.id, source, entry.detail.join(" ")),
                None => format!("{} {}", entry.id, entry.detail.join(" ")),
            };
            items.push(item);
        }
    }
    if !view.issues.is_empty() {
        items.push(Item::heading(t("Issues")));
        items.extend(view.issues.iter().map(|issue| Item::heading(safe(issue))));
    }
    items
}

fn states(entry: &ManagementEntry) -> Vec<String> {
    let mut states = Vec::new();
    match entry.enabled {
        Some(true) => states.push(t("enabled").to_owned()),
        Some(false) => states.push(t("disabled").to_owned()),
        None => {}
    }
    for state in &entry.states {
        states.push(match state {
            EntryState::Invalid => t("invalid").to_owned(),
            EntryState::Shadowed { by } => tf("shadowed by {name}", &[("name", by)]),
            EntryState::Unavailable => t("unavailable").to_owned(),
            EntryState::ReadOnly => t("read-only").to_owned(),
        });
    }
    states
}

fn entry_name(
    view: Option<&ManagementView>,
    previous: Option<&ManagementView>,
    action: &ManagementAction,
) -> Option<String> {
    view.into_iter()
        .chain(previous)
        .find_map(|view| management::entry_name(view, action))
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::session::{
        EntryDocument, ManagementGroup, ManagementReply, ManagementResult,
    };
    use crate::ui::render::panel::{strip_escapes, visible_width};
    use crate::ui::theme::{Appearance, ColorMode, palette::terminal_palette};

    fn palette() -> Palette {
        terminal_palette(ColorMode::TrueColor, Appearance::Dark)
    }

    fn entry(
        id: &str,
        label: &str,
        enabled: Option<bool>,
        states: Vec<EntryState>,
        actions: Vec<ActionKind>,
    ) -> ManagementEntry {
        ManagementEntry {
            id: id.into(),
            source: None,
            label: label.into(),
            detail: vec![
                format!("{label} does its work."),
                format!("/w/.agents/skills/{id}/SKILL.md"),
            ],
            enabled,
            states,
            actions,
            remove_verb: RemoveVerb::Remove,
            document: None,
            run: None,
        }
    }

    fn view() -> ManagementView {
        ManagementView {
            title: None,
            revision: None,
            document: None,
            create: None,
            actions: vec![ActionKind::Reload],
            groups: vec![
                ManagementGroup {
                    heading: "user".into(),
                    entries: vec![
                        entry(
                            "user:commit",
                            "commit",
                            Some(true),
                            Vec::new(),
                            vec![ActionKind::Toggle, ActionKind::UseSkill],
                        ),
                        entry(
                            "user:review",
                            "review",
                            Some(false),
                            vec![EntryState::Shadowed {
                                by: "commit".into(),
                            }],
                            vec![ActionKind::Toggle],
                        ),
                        entry("user:locked", "locked", Some(true), Vec::new(), vec![]),
                    ],
                },
                ManagementGroup {
                    heading: "project".into(),
                    entries: vec![entry(
                        "workspace:/w:deploy",
                        "deploy",
                        Some(true),
                        Vec::new(),
                        vec![ActionKind::Toggle],
                    )],
                },
            ],
            issues: vec!["/w/.agents/skills/old/SKILL.md: no name".into()],
        }
    }

    fn reply(area: Area, action: ManagementAction, result: ManagementResult) -> ManagementReply {
        ManagementReply {
            request: ManagementRequest { area, action },
            result,
        }
    }

    fn view_reply(area: Area, action: ManagementAction, view: ManagementView) -> ManagementReply {
        reply(
            area,
            action,
            ManagementResult::View {
                view: Box::new(view),
                note: None,
            },
        )
    }

    fn opened() -> ManagementPanel {
        let mut panel = ManagementPanel::new(Area::Skills, None);
        panel.set_result(&view_reply(Area::Skills, ManagementAction::List, view()));
        panel
    }

    fn shown(panel: &ManagementPanel, width: usize, rows: usize) -> Vec<String> {
        let lines = panel.render(width, rows, &palette());
        for line in &lines {
            assert_eq!(visible_width(line), width, "{line:?}");
        }
        lines.iter().map(|line| strip_escapes(line)).collect()
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, Modifiers::NONE)
    }

    fn ctrl(code: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(code), Modifiers::CTRL)
    }

    #[test]
    fn skills_list_states_by_source_without_previewing_the_selection() {
        let panel = opened();
        let text = shown(&panel, 72, 20).join("\n");
        assert!(text.contains("user"), "{text}");
        assert!(text.contains("project"), "{text}");
        assert!(text.contains("enabled"), "{text}");
        assert!(text.contains("disabled  shadowed by commit"), "{text}");
        assert!(
            !text.contains("commit does its work.")
                && !text.contains("/w/.agents/skills/user:commit/SKILL.md"),
            "{text}"
        );
        assert!(
            text.contains("/w/.agents/skills/old/SKILL.md: no name"),
            "the issues follow the entries: {text}"
        );
        assert!(
            text.contains("Enter use · Tab toggle · Ctrl+R reload · Esc close"),
            "{text}"
        );
        for width in [16, 24, 40] {
            for rows in [6, 10, 20] {
                let lines = shown(&panel, width, rows);
                assert!(lines.len() <= rows, "{width}x{rows}: {lines:?}");
            }
        }
    }

    #[test]
    fn keys_follow_the_actions_of_the_selected_entry() {
        let mut panel = opened();
        assert_eq!(
            panel.handle_key(key(KeyCode::Enter)),
            Effect::UseSkill("commit".into())
        );
        match panel.handle_key(key(KeyCode::Tab)) {
            Effect::Management(request) => {
                assert_eq!(request.area, Area::Skills);
                assert_eq!(
                    request.action,
                    ManagementAction::Toggle {
                        id: "user:commit".into(),
                        source: None,
                        enabled: false
                    }
                );
            }
            _ => panic!("expected a toggle"),
        }
        panel.set_result(&view_reply(
            Area::Skills,
            ManagementAction::Toggle {
                id: "user:commit".into(),
                source: None,
                enabled: false,
            },
            view(),
        ));
        assert!(
            shown(&panel, 72, 20)
                .join("\n")
                .contains("Disabled commit."),
            "{}",
            shown(&panel, 72, 20).join("\n")
        );
        panel.handle_key(key(KeyCode::End));
        let text = shown(&panel, 72, 20).join("\n");
        assert!(
            text.contains("Tab toggle · Ctrl+R reload · Esc close"),
            "{text}"
        );
        match panel.handle_key(ctrl('r')) {
            Effect::Management(request) => assert_eq!(request.action, ManagementAction::Reload),
            _ => panic!("expected a reload"),
        }
        panel.set_result(&view_reply(Area::Skills, ManagementAction::Reload, view()));
        assert!(shown(&panel, 72, 20).join("\n").contains("Reloaded."));
        let mut panel = opened();
        panel.handle_key(key(KeyCode::Down));
        panel.handle_key(key(KeyCode::Down));
        let text = shown(&panel, 72, 20).join("\n");
        assert!(
            text.contains("Ctrl+R reload · Esc close") && !text.contains("Enter toggle"),
            "{text}"
        );
        assert!(matches!(
            panel.handle_key(key(KeyCode::Enter)),
            Effect::None
        ));
    }

    #[test]
    fn the_line_a_panel_was_opened_with_stands_until_the_first_key() {
        let opening = "Use the line prompt or dimcode permissions.";
        let mut panel = ManagementPanel::new(Area::Permissions, Some(opening.into()));
        assert!(
            shown(&panel, 80, 20).join(" ").contains(opening),
            "the line is drawn while the read is out"
        );
        panel.set_result(&view_reply(
            Area::Permissions,
            ManagementAction::List,
            ManagementView {
                actions: vec![ActionKind::Reload],
                ..ManagementView::default()
            },
        ));
        assert!(
            shown(&panel, 80, 20).join(" ").contains(opening),
            "the opening read leaves the line"
        );
        panel.handle_key(key(KeyCode::Down));
        let text = shown(&panel, 80, 20).join(" ");
        assert!(!text.contains(opening), "{text}");
    }

    #[test]
    fn the_command_rules_area_names_its_title_and_kinds() {
        let mut panel = ManagementPanel::new(Area::Permissions, None);
        panel.set_result(&view_reply(
            Area::Permissions,
            ManagementAction::List,
            ManagementView {
                title: None,
                revision: Some("r1".into()),
                document: None,
                create: Some(serde_json::json!({
                    "command": "replace-with-a-command",
                    "match": "prefix",
                    "decision": "deny"
                })),
                actions: vec![ActionKind::Reload, ActionKind::Add],
                groups: vec![ManagementGroup {
                    heading: "user".into(),
                    entries: vec![entry(
                        "deny prefix git push",
                        "deny prefix git push",
                        None,
                        Vec::new(),
                        vec![ActionKind::Remove],
                    )],
                }],
                issues: Vec::new(),
            },
        ));
        let text = shown(&panel, 80, 20).join("\n");
        assert!(text.contains("Command rules"), "{text}");
        assert!(text.contains("user"), "{text}");
        assert!(
            text.contains("Ctrl+R reload · Ctrl+N add · Ctrl+X remove · Esc close"),
            "{text}"
        );
        let row = text
            .lines()
            .find(|line| line.contains("deny prefix git push"))
            .expect("the rule has a row");
        assert!(
            !row.contains("enabled") && !row.contains("disabled"),
            "{row}"
        );
    }

    #[test]
    fn an_empty_area_and_a_failed_read_say_so() {
        let mut panel = ManagementPanel::new(Area::Skills, None);
        assert!(shown(&panel, 40, 10).join("\n").contains("Loading..."));
        panel.set_result(&view_reply(
            Area::Skills,
            ManagementAction::List,
            ManagementView::default(),
        ));
        assert!(shown(&panel, 40, 10).join("\n").contains("No entries."));
        let mut panel = ManagementPanel::new(Area::Skills, None);
        panel.set_result(&reply(
            Area::Skills,
            ManagementAction::List,
            ManagementResult::Refused(ManagementRefusal::Refused(
                "This daemon cannot manage skills.".into(),
            )),
        ));
        assert!(
            shown(&panel, 60, 10)
                .join(" ")
                .contains("This daemon cannot manage skills.")
        );
    }

    fn hooks_view() -> ManagementView {
        ManagementView {
            title: None,
            revision: Some("user:1".into()),
            document: Some(serde_json::json!({"hooks": {}})),
            create: None,
            actions: vec![ActionKind::Reload],
            groups: vec![ManagementGroup {
                heading: "sources".into(),
                entries: vec![
                    ManagementEntry {
                        id: "user".into(),
                        source: None,
                        label: "user".into(),
                        detail: vec!["The user's own document; always in effect.".into()],
                        enabled: Some(true),
                        states: Vec::new(),
                        actions: vec![ActionKind::Edit],
                        remove_verb: RemoveVerb::Remove,
                        document: None,
                        run: None,
                    },
                    ManagementEntry {
                        id: "plugin:kit".into(),
                        source: None,
                        label: "plugin:kit".into(),
                        detail: vec!["Owned by plugin kit.".into()],
                        enabled: Some(true),
                        states: vec![EntryState::ReadOnly, EntryState::Invalid],
                        actions: vec![],
                        remove_verb: RemoveVerb::Remove,
                        document: None,
                        run: None,
                    },
                ],
            }],
            issues: Vec::new(),
        }
    }

    fn opened_hooks() -> ManagementPanel {
        let mut panel = ManagementPanel::new(Area::Hooks, None);
        panel.set_result(&view_reply(
            Area::Hooks,
            ManagementAction::List,
            hooks_view(),
        ));
        panel
    }

    #[test]
    fn edit_offers_the_document_and_a_read_only_source_offers_no_write() {
        let mut panel = opened_hooks();
        let text = shown(&panel, 72, 20).join("\n");
        assert!(text.contains("read-only  invalid"), "{text}");
        match panel.handle_key(ctrl('e')) {
            Effect::EditManagement {
                area,
                target,
                text,
                seed,
            } => {
                assert_eq!(area, Area::Hooks);
                assert_eq!(seed, None, "an area document has no seed");
                assert_eq!(
                    target,
                    WriteTarget::Area {
                        revision: "user:1".into()
                    }
                );
                assert_eq!(
                    serde_json::from_str::<serde_json::Value>(&text).unwrap(),
                    serde_json::json!({"hooks": {}})
                );
            }
            _ => panic!("expected an edit"),
        }
        assert!(matches!(
            panel.handle_key(key(KeyCode::Enter)),
            Effect::None
        ));
        panel.saving();
        assert!(shown(&panel, 72, 20).join("\n").contains("Working..."));
        panel.kept(&Area::Hooks, "/home/u/edit/hooks.json");
        let text = shown(&panel, 72, 20).join(" ");
        assert!(
            text.contains("Your text is kept in /home/u/edit/hooks.json."),
            "{text}"
        );
        let mut panel = opened_hooks();
        panel.handle_key(key(KeyCode::End));
        let text = shown(&panel, 72, 20).join("\n");
        assert!(!text.contains("Ctrl+E"), "no edit key is offered: {text}");
        assert!(matches!(
            panel.handle_key(key(KeyCode::Enter)),
            Effect::None
        ));
        assert!(matches!(panel.handle_key(ctrl('e')), Effect::None));
    }

    #[test]
    fn an_area_without_a_document_offers_no_edit() {
        let mut view = hooks_view();
        view.document = None;
        view.groups[0].entries[0].actions = vec![ActionKind::Reload];
        let mut panel = ManagementPanel::new(Area::Hooks, None);
        panel.set_result(&view_reply(Area::Hooks, ManagementAction::List, view));
        assert!(matches!(panel.handle_key(ctrl('e')), Effect::None));
        let text = reloaded(&Area::Hooks, &hooks_view());
        assert!(
            text.starts_with("Reloaded Hooks: 2 entries, 0 disabled."),
            "{text}"
        );
    }

    #[test]
    fn a_reload_summary_fits_the_area() {
        let rules = ManagementView {
            groups: vec![ManagementGroup {
                heading: "user".into(),
                entries: vec![entry(
                    "deny prefix git push",
                    "deny prefix git push",
                    None,
                    Vec::new(),
                    vec![ActionKind::Remove],
                )],
            }],
            ..ManagementView::default()
        };
        assert_eq!(
            reloaded(&Area::Permissions, &rules),
            "Reloaded Command rules: 1 entries."
        );
        assert_eq!(
            reloaded(&Area::Skills, &ManagementView::default()),
            "Reloaded Skills: 0 entries."
        );
    }

    #[test]
    fn reload_works_on_an_empty_area_and_after_a_failed_read() {
        let mut panel = ManagementPanel::new(Area::Skills, None);
        panel.set_result(&view_reply(
            Area::Skills,
            ManagementAction::List,
            ManagementView {
                actions: vec![ActionKind::Reload],
                ..ManagementView::default()
            },
        ));
        let text = shown(&panel, 60, 12).join("\n");
        assert!(text.contains("No entries."), "{text}");
        assert!(text.contains("Ctrl+R reload · Esc close"), "{text}");
        match panel.handle_key(ctrl('r')) {
            Effect::Management(request) => {
                assert_eq!(request.area, Area::Skills);
                assert_eq!(request.action, ManagementAction::Reload);
            }
            _ => panic!("expected a reload"),
        }
        let mut panel = ManagementPanel::new(Area::Skills, None);
        panel.set_result(&reply(
            Area::Skills,
            ManagementAction::List,
            ManagementResult::Refused(ManagementRefusal::Refused(
                "This daemon cannot manage skills.".into(),
            )),
        ));
        let text = shown(&panel, 60, 12).join("\n");
        assert!(text.contains("This daemon cannot manage skills."), "{text}");
        assert!(text.contains("Ctrl+R reload"), "{text}");
        match panel.handle_key(ctrl('r')) {
            Effect::Management(request) => assert_eq!(request.action, ManagementAction::List),
            _ => panic!("expected a read"),
        }
    }

    #[test]
    fn a_conflict_shows_the_newer_document() {
        let mut panel = opened_hooks();
        panel.set_result(&reply(
            Area::Hooks,
            ManagementAction::Save {
                id: None,
                source: None,
                expected_revision: "user:1".into(),
                document: serde_json::json!({"hooks": {}}),
            },
            ManagementResult::Refused(ManagementRefusal::Conflict {
                message: "The user document changed since it was read.".into(),
                view: Ok(Box::new(ManagementView {
                    title: None,
                    revision: Some("user:2".into()),
                    document: Some(serde_json::json!({"hooks": {}})),
                    actions: vec![ActionKind::Reload],
                    ..hooks_view()
                })),
            }),
        ));
        let text = shown(&panel, 72, 20).join(" ");
        assert!(
            text.contains("The user document changed since it was read."),
            "{text}"
        );
        panel.kept(&Area::Hooks, "/home/u/edit/hooks-1.json");
        let text = shown(&panel, 72, 20).join(" ");
        assert!(text.contains("Your text is kept in"), "{text}");
        assert!(text.contains("hooks-1.json"), "{text}");
        assert_eq!(
            panel.document(&WriteTarget::Area {
                revision: "user:2".into()
            }),
            Some(&serde_json::json!({"hooks": {}}))
        );
    }

    #[test]
    fn a_conflict_names_what_the_next_attempt_does_with_the_kept_text() {
        for (creating, sentence) in [
            (false, "Your next edit opens the current document."),
            (true, "Your next add reopens your text."),
        ] {
            let mut panel = opened_hooks();
            panel.set_result(&reply(
                Area::Hooks,
                ManagementAction::Save {
                    id: None,
                    source: None,
                    expected_revision: "user:1".into(),
                    document: serde_json::json!({"hooks": {}}),
                },
                ManagementResult::Refused(ManagementRefusal::Conflict {
                    message: "The user document changed since it was read; nothing was written."
                        .into(),
                    view: Ok(Box::new(hooks_view())),
                }),
            ));
            panel.conflicted(&Area::Hooks, creating, "/home/u/edit/hooks-1.json");
            let text = shown(&panel, 72, 20).join(" ");
            assert!(text.contains(sentence), "{text}");
            assert!(text.contains("Your text is kept in"), "{text}");
            assert!(text.contains("hooks-1.json"), "{text}");
        }
    }

    #[test]
    fn a_filter_narrows_the_list_and_keeps_the_keys_of_its_selection() {
        let mut panel = opened();
        for c in "lock".chars() {
            panel.handle_key(key(KeyCode::Char(c)));
        }
        let text = shown(&panel, 72, 20).join("\n");
        assert!(text.contains("locked"), "{text}");
        assert!(!text.contains("deploy"), "{text}");
        assert!(text.contains("Ctrl+R reload · Esc close"), "{text}");
        assert!(!text.contains("Enter toggle"), "{text}");
    }

    fn catalogue() -> ManagementView {
        ManagementView {
            title: None,
            revision: None,
            document: None,
            create: Some(serde_json::json!({"name": "example"})),
            actions: vec![ActionKind::Reload, ActionKind::Add],
            groups: vec![ManagementGroup {
                heading: "jobs".into(),
                entries: vec![
                    ManagementEntry {
                        id: "job-1".into(),
                        source: None,
                        label: "nightly".into(),
                        detail: vec!["every 60 minutes".into(), "no run yet".into()],
                        enabled: Some(true),
                        states: Vec::new(),
                        actions: vec![
                            ActionKind::Toggle,
                            ActionKind::Edit,
                            ActionKind::Remove,
                            ActionKind::Run,
                            ActionKind::Inspect,
                        ],
                        remove_verb: RemoveVerb::Remove,
                        document: Some(EntryDocument {
                            revision: "3".into(),
                            document: serde_json::json!({"name": "nightly"}),
                        }),
                        run: None,
                    },
                    ManagementEntry {
                        id: "job-2".into(),
                        source: None,
                        label: "release".into(),
                        detail: vec!["at 2030-01-01T00:00:00Z".into()],
                        enabled: Some(false),
                        states: vec![EntryState::Invalid],
                        actions: vec![ActionKind::Toggle],
                        remove_verb: RemoveVerb::Remove,
                        document: Some(EntryDocument {
                            revision: "7".into(),
                            document: serde_json::json!({"name": "release"}),
                        }),
                        run: None,
                    },
                ],
            }],
            issues: Vec::new(),
        }
    }

    fn opened_catalogue() -> ManagementPanel {
        let mut panel = ManagementPanel::new(Area::Scheduled, None);
        panel.set_result(&view_reply(
            Area::Scheduled,
            ManagementAction::List,
            catalogue(),
        ));
        panel
    }

    #[test]
    fn remove_asks_in_the_hint_and_the_next_key_answers_it() {
        let mut panel = opened_catalogue();
        let text = shown(&panel, 120, 20).join("\n");
        assert!(text.contains("Ctrl+X remove"), "{text}");
        assert!(matches!(panel.handle_key(ctrl('x')), Effect::None));
        let text = shown(&panel, 120, 20).join("\n");
        assert!(
            text.contains("Remove nightly? Enter confirm · Esc cancel"),
            "{text}"
        );
        assert!(matches!(
            panel.handle_key(key(KeyCode::Char('q'))),
            Effect::None
        ));
        let text = shown(&panel, 120, 20).join("\n");
        assert!(!text.contains("Remove nightly?"), "{text}");
        assert!(
            text.contains("release"),
            "the keys reached no filter: {text}"
        );
        panel.handle_key(ctrl('x'));
        match panel.handle_key(key(KeyCode::Enter)) {
            Effect::Management(request) => assert_eq!(
                request.action,
                ManagementAction::Remove {
                    id: "job-1".into(),
                    source: None,
                }
            ),
            _ => panic!("expected a remove"),
        }
    }

    #[test]
    fn a_remove_says_reset_when_the_entry_reports_reset() {
        let mut view = catalogue();
        view.groups[0].entries[0].remove_verb = RemoveVerb::Reset;
        let mut panel = ManagementPanel::new(Area::Skills, None);
        panel.set_result(&view_reply(
            Area::Skills,
            ManagementAction::List,
            view.clone(),
        ));
        assert!(matches!(panel.handle_key(ctrl('x')), Effect::None));
        let text = shown(&panel, 120, 20).join("\n");
        assert!(
            text.contains("Reset nightly? Enter confirm · Esc cancel"),
            "{text}"
        );
        assert!(!text.contains("Remove nightly?"), "{text}");
        match panel.handle_key(key(KeyCode::Enter)) {
            Effect::Management(request) => assert_eq!(
                request.action,
                ManagementAction::Remove {
                    id: "job-1".into(),
                    source: None,
                }
            ),
            _ => panic!("expected a remove"),
        }
        let mut after = view;
        after.groups[0].entries.retain(|entry| entry.id != "job-1");
        panel.set_result(&reply(
            Area::Skills,
            ManagementAction::Remove {
                id: "job-1".into(),
                source: None,
            },
            ManagementResult::View {
                view: Box::new(after),
                note: Some("Reset nightly to its catalog entry.".into()),
            },
        ));
        let text = shown(&panel, 120, 20).join(" ");
        assert!(
            text.contains("Reset nightly to its catalog entry."),
            "{text}"
        );
        assert!(!text.contains("Removed nightly."), "{text}");
    }

    #[test]
    fn an_entry_whose_owner_reports_it_unavailable_says_so() {
        let mut view = catalogue();
        view.groups[0].entries[0]
            .states
            .push(EntryState::Unavailable);
        let mut panel = ManagementPanel::new(Area::Skills, None);
        panel.set_result(&view_reply(Area::Skills, ManagementAction::List, view));
        let text = shown(&panel, 120, 20).join("\n");
        assert!(text.contains("enabled  unavailable"), "{text}");
    }

    #[test]
    fn tab_and_ctrl_x_reach_the_panel_past_the_filter() {
        let mut panel = opened_catalogue();
        for c in "night".chars() {
            panel.handle_key(key(KeyCode::Char(c)));
        }
        assert!(matches!(panel.handle_key(ctrl('x')), Effect::None));
        assert!(
            shown(&panel, 120, 20)
                .join("\n")
                .contains("Remove nightly? Enter confirm · Esc cancel"),
            "a filter does not take Ctrl+X"
        );
        panel.handle_key(key(KeyCode::Char('z')));
        match panel.handle_key(key(KeyCode::Tab)) {
            Effect::Management(request) => {
                assert!(matches!(request.action, ManagementAction::Inspect { .. }))
            }
            _ => panic!("a filter does not take Tab"),
        }
    }

    #[test]
    fn inspect_shows_the_detail_and_the_first_esc_returns_to_the_list() {
        let mut panel = opened_catalogue();
        match panel.handle_key(key(KeyCode::Tab)) {
            Effect::Management(request) => assert_eq!(
                request.action,
                ManagementAction::Inspect {
                    id: "job-1".into(),
                    source: None,
                }
            ),
            _ => panic!("expected an inspect"),
        }
        panel.set_result(&reply(
            Area::Scheduled,
            ManagementAction::Inspect {
                id: "job-1".into(),
                source: None,
            },
            ManagementResult::Detail(ManagementDetail {
                title: "Recent runs of nightly".into(),
                lines: vec!["2026-11-01T09:00:12.000Z  completed".into()],
            }),
        ));
        let text = shown(&panel, 60, 12).join("\n");
        assert!(text.contains("Recent runs of nightly"), "{text}");
        assert!(
            text.contains("2026-11-01T09:00:12.000Z  completed"),
            "{text}"
        );
        assert!(
            !text.contains("release"),
            "the detail replaces the list: {text}"
        );
        assert!(text.contains("↑↓ scroll · Esc back"), "{text}");
        assert!(matches!(panel.handle_key(key(KeyCode::Esc)), Effect::None));
        let text = shown(&panel, 60, 14).join("\n");
        assert!(
            text.contains("nightly") && text.contains("release"),
            "{text}"
        );
        assert!(matches!(panel.handle_key(key(KeyCode::Esc)), Effect::Close));
    }

    #[test]
    fn a_long_detail_scrolls() {
        let mut panel = opened_catalogue();
        panel.set_result(&reply(
            Area::Scheduled,
            ManagementAction::Inspect {
                id: "job-1".into(),
                source: None,
            },
            ManagementResult::Detail(ManagementDetail {
                title: "Recent runs of nightly".into(),
                lines: Vec::from_fn(30, |index| format!("run {index}")),
            }),
        ));
        let first = shown(&panel, 40, 8);
        assert!(first.join("\n").contains("run 0"));
        for _ in 0..4 {
            panel.handle_key(key(KeyCode::Down));
        }
        let text = shown(&panel, 40, 8).join("\n");
        assert!(text.contains("run 4"), "{text}");
        assert!(!text.contains("run 0"), "{text}");
        panel.handle_key(key(KeyCode::PageDown));
        let text = shown(&panel, 40, 8).join("\n");
        assert!(text.contains("run 10"), "{text}");
        for _ in 0..40 {
            panel.handle_key(key(KeyCode::Down));
        }
        let last = shown(&panel, 40, 8).join("\n");
        assert!(
            last.contains("run 29"),
            "the window stops at the end: {last}"
        );
    }

    #[test]
    fn add_needs_no_selection_and_opens_the_adapters_document() {
        let mut panel = ManagementPanel::new(Area::Skills, None);
        panel.set_result(&view_reply(
            Area::Skills,
            ManagementAction::List,
            ManagementView {
                actions: vec![ActionKind::Reload, ActionKind::Add],
                create: Some(serde_json::json!({"name": "example"})),
                ..ManagementView::default()
            },
        ));
        let text = shown(&panel, 60, 12).join("\n");
        assert!(text.contains("No entries."), "{text}");
        assert!(
            text.contains("Ctrl+R reload · Ctrl+N add · Esc close"),
            "{text}"
        );
        match panel.handle_key(ctrl('n')) {
            Effect::EditManagement {
                area,
                target,
                text,
                seed,
            } => {
                assert_eq!(area, Area::Skills);
                assert_eq!(target, WriteTarget::Create);
                assert_eq!(seed, None, "a create document has no seed");
                assert_eq!(
                    serde_json::from_str::<serde_json::Value>(&text).unwrap(),
                    serde_json::json!({"name": "example"})
                );
            }
            _ => panic!("expected an editor draft"),
        }
        let mut panel = ManagementPanel::new(Area::Skills, None);
        panel.set_result(&view_reply(
            Area::Skills,
            ManagementAction::List,
            ManagementView {
                actions: vec![ActionKind::Add],
                ..ManagementView::default()
            },
        ));
        assert!(matches!(panel.handle_key(ctrl('n')), Effect::None));
    }

    #[test]
    fn edit_offers_an_entrys_own_document() {
        let mut panel = opened_catalogue();
        let target = match panel.handle_key(ctrl('e')) {
            Effect::EditManagement { target, text, .. } => {
                assert_eq!(
                    serde_json::from_str::<serde_json::Value>(&text).unwrap(),
                    serde_json::json!({"name": "nightly"})
                );
                target
            }
            _ => panic!("expected an edit"),
        };
        assert_eq!(
            target,
            WriteTarget::Entry {
                id: "job-1".into(),
                source: None,
                revision: "3".into()
            }
        );
        assert_eq!(
            panel.document(&target),
            Some(&serde_json::json!({"name": "nightly"}))
        );
    }

    #[test]
    fn run_sends_the_entrys_operation_and_shows_what_the_owner_answered() {
        let mut panel = opened_catalogue();
        match panel.handle_key(ctrl('t')) {
            Effect::Management(request) => {
                assert_eq!(
                    request.action,
                    ManagementAction::Run {
                        id: "job-1".into(),
                        source: None,
                        document: None,
                        seed: None,
                    }
                )
            }
            _ => panic!("expected a run"),
        }
        panel.set_result(&reply(
            Area::Scheduled,
            ManagementAction::Run {
                id: "job-1".into(),
                source: None,
                document: None,
                seed: None,
            },
            ManagementResult::View {
                view: Box::new(catalogue()),
                note: Some("Run nightly: skipped (overlap).".into()),
            },
        ));
        let text = shown(&panel, 100, 20).join(" ");
        assert!(text.contains("Run nightly: skipped (overlap)."), "{text}");
    }

    #[test]
    fn run_opens_the_editor_on_an_entrys_input_document() {
        let mut view = catalogue();
        view.groups[0].entries[0].run = Some(serde_json::json!({"target": "", "style": "concise"}));
        let mut panel = ManagementPanel::new(Area::Skills, None);
        panel.set_result(&view_reply(Area::Skills, ManagementAction::List, view));
        match panel.handle_key(ctrl('t')) {
            Effect::EditManagement {
                area,
                target,
                text,
                seed,
            } => {
                assert_eq!(area, Area::Skills);
                assert_eq!(
                    target,
                    WriteTarget::Run {
                        id: "job-1".into(),
                        source: None,
                    }
                );
                assert_eq!(
                    seed,
                    Some(serde_json::json!({"target": "", "style": "concise"})),
                    "the run's editor carries the document it opened with"
                );
                assert_eq!(
                    serde_json::from_str::<serde_json::Value>(&text).unwrap(),
                    serde_json::json!({"target": "", "style": "concise"})
                );
            }
            _ => panic!("expected the run's editor"),
        }
    }

    #[test]
    fn a_remove_names_the_entry_it_removed() {
        let mut panel = opened_catalogue();
        panel.handle_key(ctrl('x'));
        panel.handle_key(key(KeyCode::Enter));
        let mut after = catalogue();
        after.groups[0].entries.retain(|entry| entry.id != "job-1");
        panel.set_result(&view_reply(
            Area::Scheduled,
            ManagementAction::Remove {
                id: "job-1".into(),
                source: None,
            },
            after,
        ));
        let text = shown(&panel, 100, 20).join(" ");
        assert!(text.contains("Removed nightly."), "{text}");
        assert!(!text.contains("Removed job-1."), "{text}");
    }

    #[test]
    fn an_applied_remove_shows_its_line_and_draws_the_read_error_once() {
        let mut panel = opened_catalogue();
        panel.handle_key(ctrl('x'));
        panel.handle_key(key(KeyCode::Enter));
        panel.set_result(&reply(
            Area::Scheduled,
            ManagementAction::Remove {
                id: "job-1".into(),
                source: None,
            },
            ManagementResult::Applied {
                note: None,
                read_error: "the scheduler is unavailable".into(),
            },
        ));
        let text = shown(&panel, 100, 20).join("\n");
        assert!(text.contains("Removed nightly."), "{text}");
        assert!(!text.contains("Removed job-1."), "{text}");
        assert_eq!(
            text.matches("the scheduler is unavailable").count(),
            1,
            "the read error is drawn once: {text}"
        );
    }

    #[test]
    fn an_applied_toggle_names_the_entrys_label() {
        let mut panel = opened_catalogue();
        panel.handle_key(key(KeyCode::Enter));
        panel.set_result(&reply(
            Area::Scheduled,
            ManagementAction::Toggle {
                id: "job-1".into(),
                source: None,
                enabled: false,
            },
            ManagementResult::Applied {
                note: None,
                read_error: "the scheduler is unavailable".into(),
            },
        ));
        let text = shown(&panel, 100, 20).join("\n");
        assert!(text.contains("Disabled nightly."), "{text}");
        assert!(!text.contains("Disabled job-1."), "{text}");
    }

    #[test]
    fn an_applied_run_keeps_the_owners_answer_and_draws_the_read_error_once() {
        let mut panel = opened_catalogue();
        panel.handle_key(ctrl('t'));
        panel.set_result(&reply(
            Area::Scheduled,
            ManagementAction::Run {
                id: "job-1".into(),
                source: None,
                document: None,
                seed: None,
            },
            ManagementResult::Applied {
                note: Some("Run nightly: skipped (overlap).".into()),
                read_error: "the scheduler is unavailable".into(),
            },
        ));
        let text = shown(&panel, 100, 20).join("\n");
        assert!(text.contains("Run nightly: skipped (overlap)."), "{text}");
        assert_eq!(
            text.matches("the scheduler is unavailable").count(),
            1,
            "the read error is drawn once: {text}"
        );
    }

    #[test]
    fn owner_text_is_sanitized_before_it_is_drawn() {
        let mut view = catalogue();
        view.groups[0].heading = "jobs\u{1b}[2J".into();
        view.groups[0].entries[0].label = "nightly\u{1b}[2J".into();
        view.groups[0].entries[0].detail = vec!["every 60 minutes\u{1b}[2J".into()];
        view.issues = vec!["an issue\u{1b}[2J".into()];
        let mut panel = ManagementPanel::new(Area::Skills, None);
        panel.set_result(&reply(
            Area::Skills,
            ManagementAction::Run {
                id: "job-1".into(),
                source: None,
                document: None,
                seed: None,
            },
            ManagementResult::View {
                view: Box::new(view),
                note: Some("Run nightly\u{1b}[2J.".into()),
            },
        ));
        let text = panel.render(100, 20, &palette()).join("\n");
        assert!(!text.contains("[2J"), "{text}");
        assert!(text.contains("nightly"), "{text}");
        panel.set_result(&reply(
            Area::Skills,
            ManagementAction::Inspect {
                id: "job-1".into(),
                source: None,
            },
            ManagementResult::Detail(ManagementDetail {
                title: "Recent runs of nightly\u{1b}[2J".into(),
                lines: vec!["2026-11-01T09:00:12.000Z  completed\u{1b}[2J".into()],
            }),
        ));
        let text = panel.render(60, 12, &palette()).join("\n");
        assert!(!text.contains("[2J"), "{text}");
        assert!(text.contains("Recent runs of nightly"), "{text}");
    }

    #[test]
    fn the_mcp_panel_names_its_run_kind_test() {
        let view = ManagementView {
            title: None,
            revision: None,
            document: None,
            create: Some(serde_json::json!({})),
            actions: vec![ActionKind::Reload],
            groups: vec![ManagementGroup {
                heading: "user".into(),
                entries: vec![entry(
                    "docs",
                    "docs",
                    Some(true),
                    Vec::new(),
                    vec![ActionKind::Run, ActionKind::Inspect],
                )],
            }],
            issues: Vec::new(),
        };
        let mut panel = ManagementPanel::new(Area::Mcp, None);
        panel.set_result(&view_reply(Area::Mcp, ManagementAction::List, view));
        let text = shown(&panel, 100, 20).join("\n");
        assert!(text.contains("MCP"), "the title is the area's: {text}");
        assert!(
            text.contains("Ctrl+T test") && !text.contains("Ctrl+T run"),
            "{text}"
        );
        match panel.handle_key(ctrl('t')) {
            Effect::Management(request) => {
                assert_eq!(request.area, Area::Mcp);
                assert_eq!(
                    request.action,
                    ManagementAction::Run {
                        id: "docs".into(),
                        source: None,
                        document: None,
                        seed: None,
                    }
                );
            }
            _ => panic!("expected a run"),
        }
    }

    fn two_sources() -> ManagementView {
        let mut user = entry(
            "docs",
            "docs",
            Some(true),
            Vec::new(),
            vec![ActionKind::Toggle, ActionKind::Remove, ActionKind::Inspect],
        );
        user.source = Some("user".into());
        user.detail = vec!["user · stdio · enabled".into(), "Executable: npx".into()];
        let mut project = entry(
            "docs",
            "docs",
            None,
            vec![EntryState::Invalid],
            vec![ActionKind::Remove],
        );
        project.source = Some("project".into());
        project.detail = vec![
            "project · invalid".into(),
            "MCP server docs: field type must be http or sse".into(),
        ];
        ManagementView {
            actions: vec![ActionKind::Reload],
            groups: vec![
                ManagementGroup {
                    heading: "user".into(),
                    entries: vec![user],
                },
                ManagementGroup {
                    heading: "project".into(),
                    entries: vec![project],
                },
            ],
            ..ManagementView::default()
        }
    }

    #[test]
    fn rows_keep_two_sources_of_one_id_apart() {
        let mut panel = ManagementPanel::new(Area::Mcp, None);
        panel.set_result(&view_reply(
            Area::Mcp,
            ManagementAction::List,
            two_sources(),
        ));
        assert!(
            shown(&panel, 100, 20)
                .join("\n")
                .contains("Executable: npx"),
            "the user row is selected first"
        );
        panel.handle_key(key(KeyCode::Down));
        let text = shown(&panel, 100, 20).join("\n");
        assert!(text.contains("must be http or sse"), "{text}");
        assert!(matches!(
            panel.handle_key(key(KeyCode::Enter)),
            Effect::None
        ));
        assert!(matches!(panel.handle_key(ctrl('x')), Effect::None));
        assert!(
            shown(&panel, 100, 20)
                .join(" ")
                .contains("Remove docs? Enter confirm · Esc cancel")
        );
        match panel.handle_key(key(KeyCode::Enter)) {
            Effect::Management(request) => assert_eq!(
                request.action,
                ManagementAction::Remove {
                    id: "docs".into(),
                    source: Some("project".into()),
                }
            ),
            _ => panic!("expected a remove"),
        }
        let mut panel = ManagementPanel::new(Area::Mcp, None);
        panel.set_result(&view_reply(
            Area::Mcp,
            ManagementAction::List,
            two_sources(),
        ));
        panel.handle_key(ctrl('x'));
        match panel.handle_key(key(KeyCode::Enter)) {
            Effect::Management(request) => assert_eq!(
                request.action,
                ManagementAction::Remove {
                    id: "docs".into(),
                    source: Some("user".into()),
                }
            ),
            _ => panic!("expected a remove"),
        }
    }

    #[test]
    fn a_remove_names_the_source_of_the_broken_row_it_came_from() {
        let broken = |source: &str, error: &str| {
            let mut row = entry(
                "docs",
                "docs",
                None,
                vec![EntryState::Invalid],
                vec![ActionKind::Remove],
            );
            row.source = Some(source.into());
            row.detail = vec![format!("{source} · invalid"), error.into()];
            row
        };
        let view = ManagementView {
            actions: vec![ActionKind::Reload],
            groups: vec![
                ManagementGroup {
                    heading: "user".into(),
                    entries: vec![broken("user", "the user entry did not decode")],
                },
                ManagementGroup {
                    heading: "project".into(),
                    entries: vec![broken("project", "the project entry did not decode")],
                },
            ],
            ..ManagementView::default()
        };
        let mut panel = ManagementPanel::new(Area::Mcp, None);
        panel.set_result(&view_reply(Area::Mcp, ManagementAction::List, view));
        panel.handle_key(key(KeyCode::Down));
        assert!(
            shown(&panel, 100, 20)
                .join("\n")
                .contains("the project entry did not decode"),
            "the second broken row is selected"
        );
        panel.handle_key(ctrl('x'));
        match panel.handle_key(key(KeyCode::Enter)) {
            Effect::Management(request) => assert_eq!(
                request.action,
                ManagementAction::Remove {
                    id: "docs".into(),
                    source: Some("project".into()),
                }
            ),
            _ => panic!("expected a remove"),
        }
    }

    #[test]
    fn a_toggle_and_an_inspect_carry_the_rows_source() {
        let listed = |source: &str| {
            let mut row = entry(
                "docs",
                "docs",
                Some(source == "user"),
                Vec::new(),
                vec![ActionKind::Toggle, ActionKind::Inspect],
            );
            row.source = Some(source.into());
            row
        };
        let view = || ManagementView {
            actions: vec![ActionKind::Reload],
            groups: vec![
                ManagementGroup {
                    heading: "user".into(),
                    entries: vec![listed("user")],
                },
                ManagementGroup {
                    heading: "project".into(),
                    entries: vec![listed("project")],
                },
            ],
            ..ManagementView::default()
        };
        let mut panel = ManagementPanel::new(Area::Mcp, None);
        panel.set_result(&view_reply(Area::Mcp, ManagementAction::List, view()));
        panel.handle_key(key(KeyCode::Down));
        match panel.handle_key(key(KeyCode::Enter)) {
            Effect::Management(request) => assert_eq!(
                request.action,
                ManagementAction::Toggle {
                    id: "docs".into(),
                    source: Some("project".into()),
                    enabled: true,
                }
            ),
            _ => panic!("expected a toggle"),
        }
        let mut panel = ManagementPanel::new(Area::Mcp, None);
        panel.set_result(&view_reply(Area::Mcp, ManagementAction::List, view()));
        panel.handle_key(key(KeyCode::Down));
        match panel.handle_key(key(KeyCode::Tab)) {
            Effect::Management(request) => assert_eq!(
                request.action,
                ManagementAction::Inspect {
                    id: "docs".into(),
                    source: Some("project".into()),
                }
            ),
            _ => panic!("expected an inspect"),
        }
    }
}
