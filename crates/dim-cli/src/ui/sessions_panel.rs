use crate::model::session::{
    ActiveSessionItem, ActiveSessionsError, Command, DeleteOutcome, SessionItem, SessionsScope,
    stored_title,
};
use crate::sanitize::safe_line;
use crate::ui::i18n::{t, tf};
use crate::ui::list_panel::{Event, Item, ListPanel};
use crate::ui::prompts::Effect;
use crate::ui::terminal::{KeyCode, KeyEvent, Modifiers};
use crate::ui::theme::Palette;
use crate::ui::tilde;
use std::time::{Duration, Instant};

pub(crate) const HINT: &str =
    "Enter open · Ctrl+X delete · Ctrl+S scope · Ctrl+R refresh · Esc close";
const LIVE_HINT: &str = "Enter attach · Ctrl+R refresh · Esc back";
const LIVE_NOW_ID: &str = "__live_now__";
const TITLE_WORKSPACE: &str = "Sessions · This workspace";
const TITLE_REPOSITORY: &str = "Sessions · This repository";
const TITLE_ALL: &str = "Sessions · All workspaces";
const EMPTY_WORKSPACE: &str = "No saved sessions in this workspace. Ctrl+S shows more.";
const EMPTY_OTHER: &str = "No saved sessions yet.";
const LIVE_EMPTY: &str = "No sessions are running on this computer.";
const LIVE_UNAVAILABLE: &str = "Live sessions are not available on this server version.";

struct DeleteTarget {
    id: String,
    name: String,
}

enum ActiveState {
    Loading,
    Loaded(Vec<ActiveSessionItem>),
    Unsupported,
    Failed(String),
}

pub struct SessionsPanel {
    pub(super) id: uuid::Uuid,
    list: ListPanel,
    live: Option<Box<ListPanel>>,
    current_session_id: Option<String>,
    request_id: Option<String>,
    active_request_id: Option<String>,
    active_due: bool,
    active_state: ActiveState,
    paged: Option<bool>,
    due: Option<Instant>,
    append: bool,
    next_cursor: Option<String>,
    show_acp: bool,
    scope: SessionsScope,
    repository: Option<Vec<String>>,
    names: std::collections::HashMap<String, (String, bool)>,
    last_items_empty: bool,
    confirming: Option<DeleteTarget>,
    busy: bool,
}

impl SessionsPanel {
    pub fn new(show_acp: bool) -> Self {
        Self {
            id: uuid::Uuid::new_v4(),
            live: None,
            current_session_id: None,
            request_id: None,
            active_request_id: None,
            active_due: true,
            active_state: ActiveState::Loading,
            paged: None,
            due: Some(Instant::now()),
            append: false,
            next_cursor: None,
            show_acp,
            scope: SessionsScope::Local(None),
            repository: None,
            names: std::collections::HashMap::new(),
            last_items_empty: false,
            confirming: None,
            busy: false,
            list: ListPanel::new(
                TITLE_WORKSPACE,
                t(HINT),
                "Loading sessions...",
                EMPTY_WORKSPACE,
                "No matching sessions.",
                true,
            ),
        }
    }

    pub fn with_current_session(mut self, session_id: Option<String>) -> Self {
        self.current_session_id = session_id;
        self
    }

    fn empty_text_key(&self) -> &'static str {
        match &self.scope {
            SessionsScope::Local(None) => EMPTY_WORKSPACE,
            SessionsScope::Local(Some(workspaces)) if workspaces.len() > 1 => EMPTY_OTHER,
            SessionsScope::Local(Some(_)) => EMPTY_WORKSPACE,
            SessionsScope::All => EMPTY_OTHER,
        }
    }

    fn live_row_label(&self) -> String {
        match &self.active_state {
            ActiveState::Loaded(items) => {
                tf("Live now ({count})", &[("count", &items.len().to_string())])
            }
            ActiveState::Loading | ActiveState::Unsupported | ActiveState::Failed(_) => {
                t("Live now").to_owned()
            }
        }
    }

    fn sync_empty_notes(&mut self) {
        if self.last_items_empty && self.list.query().trim().is_empty() {
            self.list
                .set_notes(vec![t(self.empty_text_key()).to_owned()]);
        } else {
            self.list.set_notes(Vec::new());
        }
    }

    fn catalog_rows(&self, items: Vec<SessionItem>) -> (Vec<Item>, Option<String>) {
        let first_session = items.first().map(|item| item.id.clone());
        let mut rows = session_rows(items, self.names_workspaces());
        let show_live = self.list.query().trim().is_empty() || self.paged == Some(false);
        if show_live {
            let mut entry = Item::new(LIVE_NOW_ID, self.live_row_label(), "");
            entry.search = "live now".into();
            rows.insert(0, entry);
        }
        (rows, first_session)
    }

    pub fn set_items(&mut self, items: Result<Vec<SessionItem>, String>) {
        if self.paged.is_none() {
            self.paged = Some(false);
        }
        match items {
            Ok(items) => {
                self.last_items_empty = items.is_empty();
                self.names = item_names(&items);
                let (rows, first_session) = self.catalog_rows(items);
                let preselect = first_session.or_else(|| Some(LIVE_NOW_ID.to_owned()));
                self.sync_empty_notes();
                self.list.set_items(Ok(rows), preselect.as_deref());
            }
            Err(error) => {
                self.last_items_empty = false;
                self.list.set_notes(Vec::new());
                self.list.set_items(Err(error), None);
            }
        }
    }

    pub fn page(
        &mut self,
        id: &str,
        paged: bool,
        result: Result<(Vec<SessionItem>, Option<String>), String>,
    ) {
        if self.request_id.as_deref() != Some(id) {
            return;
        }
        self.request_id = None;
        self.paged = Some(paged);
        self.list.remote_filter(paged);
        match result {
            Ok((items, next_cursor)) => {
                self.next_cursor = next_cursor;
                let names = item_names(&items);
                if self.append {
                    let rows = session_rows(items, self.names_workspaces());
                    self.names.extend(names);
                    self.list.append_items(rows);
                } else {
                    let selected = self.list.selected_id();
                    self.last_items_empty = items.is_empty();
                    self.names = names;
                    let (rows, first_session) = self.catalog_rows(items);
                    let preselect = selected
                        .or(first_session)
                        .or_else(|| Some(LIVE_NOW_ID.to_owned()));
                    self.sync_empty_notes();
                    self.list.set_items(Ok(rows), preselect.as_deref());
                }
            }
            Err(error) => self.set_items(Err(error)),
        }
    }

    pub fn active_sessions(
        &mut self,
        id: &str,
        result: Result<Vec<ActiveSessionItem>, ActiveSessionsError>,
    ) {
        if self.active_request_id.as_deref() != Some(id) {
            return;
        }
        self.active_request_id = None;
        self.active_state = match result {
            Ok(mut items) => {
                sort_active_items(&mut items);
                ActiveState::Loaded(items)
            }
            Err(ActiveSessionsError::Unsupported) => ActiveState::Unsupported,
            Err(ActiveSessionsError::Failed(error)) => ActiveState::Failed(error),
        };
        self.list.set_label(LIVE_NOW_ID, self.live_row_label());
        if self.live.is_some() {
            self.sync_live_list();
        }
    }

    fn open_live(&mut self) {
        let mut live = ListPanel::new(
            "Live now",
            t(LIVE_HINT),
            "Loading live sessions...",
            LIVE_EMPTY,
            "No matching sessions.",
            true,
        )
        .without_filter();
        live.loading();
        self.live = Some(Box::new(live));
        self.sync_live_list();
        self.active_request_id = None;
        self.active_due = true;
    }

    fn sync_live_list(&mut self) {
        let Some(live) = &mut self.live else {
            return;
        };
        match &self.active_state {
            ActiveState::Loading => {
                live.set_title(t("Live now"));
                live.set_empty_text(LIVE_EMPTY);
                live.loading();
            }
            ActiveState::Unsupported => {
                live.set_title(t("Live now"));
                live.set_empty_text(LIVE_UNAVAILABLE);
                live.set_items(Ok(Vec::new()), None);
            }
            ActiveState::Failed(error) => {
                live.set_title(t("Live now"));
                live.set_empty_text(LIVE_EMPTY);
                live.set_items(Err(error.clone()), None);
            }
            ActiveState::Loaded(items) => {
                live.set_title(tf(
                    "Live now ({count})",
                    &[("count", &items.len().to_string())],
                ));
                live.set_empty_text(LIVE_EMPTY);
                let now = now_ms();
                let selected = live.selected_id();
                let rows = items
                    .iter()
                    .map(|session| {
                        let base =
                            safe_line(&session_label(session.title.as_deref(), None, &session.id));
                        let label =
                            if self.current_session_id.as_deref() == Some(session.id.as_str()) {
                                format!("{base} {}", t("(current)"))
                            } else {
                                base
                            };
                        let state = if session.running {
                            t("running")
                        } else {
                            t("attached")
                        };
                        let cwd = safe_line(&tilde(&session.cwd));
                        let detail = match session.updated_at {
                            Some(updated_at) => {
                                format!("{state} · {cwd} · {}", relative_time(updated_at, now))
                            }
                            None => format!("{state} · {cwd}"),
                        };
                        let mut row = Item::new(session.id.clone(), label, detail);
                        row.active = true;
                        row
                    })
                    .collect();
                live.set_items(Ok(rows), selected.as_deref());
            }
        }
    }

    pub fn request(&mut self) -> Option<Command> {
        if self.live.is_none() {
            let reset = self.due.is_some_and(|due| Instant::now() >= due);
            if (self.due.is_none() || reset)
                && (reset
                    || (self.request_id.is_none()
                        && self.list.near_end()
                        && self.next_cursor.is_some()))
            {
                self.due = None;
                self.append = !reset;
                let id = uuid::Uuid::new_v4().to_string();
                self.request_id = Some(id.clone());
                return Some(Command::ListSessions {
                    id,
                    query: self.list.query().trim().to_owned(),
                    cursor: if reset { None } else { self.next_cursor.take() },
                    show_acp: self.show_acp,
                    scope: self.scope.clone(),
                });
            }
        }
        if self.active_due && self.active_request_id.is_none() {
            self.active_due = false;
            let id = uuid::Uuid::new_v4().to_string();
            self.active_request_id = Some(id.clone());
            return Some(Command::ListActiveSessions { id });
        }
        None
    }

    pub fn repository(&mut self, launch_workspace: &str, workspaces: Vec<String>) {
        if workspaces.is_empty() {
            return;
        }
        if matches!(self.scope, SessionsScope::Local(_)) {
            self.list.set_title(t(TITLE_REPOSITORY));
            if workspaces.len() > 1 {
                self.list.set_empty_text(EMPTY_OTHER);
            }
            if workspaces.as_slice() != [launch_workspace] {
                self.drop_page();
            }
            self.scope = SessionsScope::Local(Some(workspaces.clone()));
            self.sync_empty_notes();
        }
        self.repository = Some(workspaces);
    }

    pub fn refresh(&mut self) {
        if let Some(live) = &mut self.live {
            self.active_request_id = None;
            self.active_due = true;
            live.loading();
            return;
        }
        self.drop_page();
        self.active_request_id = None;
        self.active_due = true;
        self.list.loading();
    }

    fn drop_page(&mut self) {
        self.request_id = None;
        self.next_cursor = None;
        self.due = Some(Instant::now());
    }

    fn filter_changed(&mut self) {
        if self.paged != Some(false) {
            self.drop_page();
            self.due = Some(Instant::now() + Duration::from_millis(150));
            self.list.loading();
        }
    }

    pub fn paste(&mut self, text: &str) {
        if self.live.is_some() {
            return;
        }
        self.list.paste(text);
        self.filter_changed();
    }

    fn names_workspaces(&self) -> bool {
        match &self.scope {
            SessionsScope::All => true,
            SessionsScope::Local(Some(workspaces)) => workspaces.len() > 1,
            SessionsScope::Local(None) => false,
        }
    }

    fn next_scope(&self) -> SessionsScope {
        match &self.scope {
            SessionsScope::Local(_) => SessionsScope::All,
            SessionsScope::All => SessionsScope::Local(self.repository.clone()),
        }
    }

    fn cycle_scope(&mut self) {
        self.scope = self.next_scope();
        let (title, empty) = match &self.scope {
            SessionsScope::Local(None) => (TITLE_WORKSPACE, EMPTY_WORKSPACE),
            SessionsScope::Local(Some(workspaces)) if workspaces.len() > 1 => {
                (TITLE_REPOSITORY, EMPTY_OTHER)
            }
            SessionsScope::Local(Some(_)) => (TITLE_REPOSITORY, EMPTY_WORKSPACE),
            SessionsScope::All => (TITLE_ALL, EMPTY_OTHER),
        };
        self.list.set_title(t(title));
        self.list.set_empty_text(empty);
        self.sync_empty_notes();
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Effect {
        if let Some(live) = &mut self.live {
            return match live.handle_key(key) {
                Event::None => Effect::None,
                Event::Close => {
                    self.live = None;
                    Effect::None
                }
                Event::Pick { id, .. } => Effect::Resume(id),
                Event::Refresh => Effect::Refresh,
            };
        }
        if let Some(target) = self.confirming.take() {
            self.restore_hint();
            if key.code != KeyCode::Enter {
                return Effect::None;
            }
            self.busy = true;
            return Effect::DeleteSession {
                session_id: target.id,
                name: target.name,
            };
        }
        if self.busy {
            return match key.code {
                KeyCode::Esc => Effect::Close,
                _ => Effect::None,
            };
        }
        self.sync_empty_notes();
        if key.code == KeyCode::Char('x') && key.mods.contains(Modifiers::CTRL) {
            return match self.list.selected_id() {
                Some(id) if id != LIVE_NOW_ID => {
                    let name = self
                        .names
                        .get(&id)
                        .map(|(name, _)| name.clone())
                        .unwrap_or_else(|| id.clone());
                    self.list.set_confirmation(
                        tf("Delete \"{name}\"?", &[("name", &safe_line(&name))]),
                        t("Enter confirm").to_owned(),
                        t("Esc cancel").to_owned(),
                    );
                    self.confirming = Some(DeleteTarget { id, name });
                    Effect::None
                }
                _ => Effect::None,
            };
        }
        if key.code == KeyCode::Char('s') && key.mods.contains(Modifiers::CTRL) {
            self.cycle_scope();
            return Effect::Refresh;
        }
        let before = self.list.query().to_owned();
        let event = self.list.handle_key(key);
        if before != self.list.query() {
            self.filter_changed();
        }
        match event {
            Event::None => Effect::None,
            Event::Close => Effect::Close,
            Event::Pick { id, .. } if id == LIVE_NOW_ID => {
                self.open_live();
                Effect::None
            }
            Event::Pick { id, .. } => {
                if self.names.get(&id).is_some_and(|(_, closed)| *closed) {
                    self.list.set_notes(vec![tf(
                        "This session is closed and cannot be resumed. Read its stored history with dimcode export {id} using the same --home.",
                        &[("id", &id)],
                    )]);
                    Effect::None
                } else {
                    Effect::Resume(id)
                }
            }
            Event::Refresh => Effect::Refresh,
        }
    }

    fn restore_hint(&mut self) {
        self.list.set_hint(t(HINT).to_owned());
    }

    pub fn settled(&mut self, session_id: &str, outcome: &DeleteOutcome) {
        self.busy = false;
        self.confirming = None;
        self.restore_hint();
        match outcome {
            DeleteOutcome::Deleted => self.list.remove(session_id),
            DeleteOutcome::NothingRemoved => self.refresh(),
            DeleteOutcome::Unsupported
            | DeleteOutcome::ClosedNotRemoved(_)
            | DeleteOutcome::Failed(_) => {}
        }
    }

    pub fn cursor(&self, width: usize) -> Option<(usize, usize)> {
        if let Some(live) = &self.live {
            return live.cursor(width);
        }
        self.list.cursor(width)
    }

    pub fn mouse_item(&self, row: usize) -> Option<(std::ops::Range<usize>, String)> {
        if self.busy || self.confirming.is_some() {
            return None;
        }
        if let Some(live) = &self.live {
            return live
                .mouse_item(row)
                .map(|(cells, id)| (cells, format!("{}/live/{}", self.id, id)));
        }
        self.list
            .mouse_item(row)
            .filter(|(_, id)| {
                id == LIVE_NOW_ID || self.names.get(id).is_some_and(|(_, closed)| !closed)
            })
            .map(|(cells, id)| (cells, format!("{}/{}", self.id, id)))
    }

    pub fn select_mouse_item(&mut self, row: usize) -> bool {
        if self.mouse_item(row).is_none() {
            return false;
        }
        if let Some(live) = &mut self.live {
            live.select_mouse_item(row)
        } else {
            self.list.select_mouse_item(row)
        }
    }

    pub fn render(&self, width: usize, rows: usize, p: &Palette) -> Vec<String> {
        if let Some(live) = &self.live {
            return live.render(width, rows, p);
        }
        self.list.render(width, rows, p)
    }
}

fn sort_active_items(items: &mut [ActiveSessionItem]) {
    items.sort_by(|left, right| match (left.updated_at, right.updated_at) {
        (Some(left_time), Some(right_time)) => right_time
            .cmp(&left_time)
            .then_with(|| left.id.cmp(&right.id)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
}

fn item_names(items: &[SessionItem]) -> std::collections::HashMap<String, (String, bool)> {
    items
        .iter()
        .map(|item| (item.id.clone(), (safe_line(&label(item)), item.closed)))
        .collect()
}

fn session_rows(items: Vec<SessionItem>, workspaces: bool) -> Vec<Item> {
    let now = now_ms();
    items
        .iter()
        .map(|item| {
            let mut detail = if workspaces {
                format!(
                    "{} · {}",
                    relative_time(item.updated_at, now),
                    tilde(&item.cwd)
                )
            } else {
                relative_time(item.updated_at, now)
            };
            if item.closed {
                detail.push_str(" · ");
                detail.push_str(t("Session closed"));
            }
            let mut row = Item::new(
                item.id.clone(),
                match tag(item.origin.as_deref()) {
                    Some(tag) => format!("{tag} {}", label(item)),
                    None => label(item),
                },
                detail,
            );
            row.search = search_text(item);
            row
        })
        .collect()
}

fn search_text(item: &SessionItem) -> String {
    [
        item.title.as_deref(),
        Some(item.id.as_str()),
        Some(item.cwd.as_str()),
        Some(item.model.as_str()),
        item.preview.as_deref(),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ")
}

fn tag(origin: Option<&str>) -> Option<&'static str> {
    match origin {
        Some("acp") => Some("[ACP ]"),
        Some("internal") => Some("[Agent]"),
        Some("client") | Some("unknown") => Some("[Chat]"),
        _ => None,
    }
}

pub fn label(item: &SessionItem) -> String {
    session_label(item.title.as_deref(), item.preview.as_deref(), &item.id)
}

pub(crate) fn session_label(title: Option<&str>, preview: Option<&str>, id: &str) -> String {
    if let Some(title) = stored_title(title) {
        return title.to_owned();
    }
    let preview = preview.map(str::trim).unwrap_or("");
    if !preview.is_empty() {
        return preview.replace('\n', " ");
    }
    title
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map_or_else(|| id.to_owned(), str::to_owned)
}

pub fn relative_time(updated_at: u64, now: u64) -> String {
    let elapsed = now.saturating_sub(updated_at);
    const MINUTE: u64 = 60_000;
    const HOUR: u64 = 60 * MINUTE;
    const DAY: u64 = 24 * HOUR;
    if elapsed < MINUTE {
        t("now").to_owned()
    } else if elapsed < HOUR {
        tf(
            "{count}m ago",
            &[("count", &(elapsed / MINUTE).to_string())],
        )
    } else if elapsed < DAY {
        tf("{count}h ago", &[("count", &(elapsed / HOUR).to_string())])
    } else {
        tf("{count}d ago", &[("count", &(elapsed / DAY).to_string())])
    }
}

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::terminal::{KeyCode, Modifiers};
    use crate::ui::theme::{Appearance, ColorMode, palette::terminal_palette};

    fn item(id: &str, title: Option<&str>, preview: Option<&str>) -> SessionItem {
        SessionItem {
            id: id.into(),
            title: title.map(str::to_owned),
            preview: preview.map(str::to_owned),
            cwd: "/work/alpha".into(),
            updated_at: 0,
            model: "p/m".into(),
            origin: Some("client".into()),
            closed: false,
        }
    }

    fn shown(panel: &SessionsPanel) -> String {
        let palette = terminal_palette(ColorMode::TrueColor, Appearance::Dark);
        panel
            .render(72, 12, &palette)
            .iter()
            .map(|row| crate::ui::render::panel::strip_escapes(row))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn ctrl_s(panel: &mut SessionsPanel) -> SessionsScope {
        let effect = panel.handle_key(KeyEvent::new(KeyCode::Char('s'), Modifiers::CTRL));
        assert!(matches!(effect, Effect::Refresh));
        panel.refresh();
        match panel.request() {
            Some(Command::ListSessions { scope, cursor, .. }) => {
                assert!(cursor.is_none(), "a scope change reads the first page");
                scope
            }
            _ => panic!("a scope change asks for the first page"),
        }
    }

    #[test]
    fn label_prefers_a_real_name_then_the_first_message() {
        assert_eq!(label(&item("a", Some("Fix bug"), Some("hi"))), "Fix bug");
        assert_eq!(
            label(&item("a", Some("New session"), Some("hello there"))),
            "hello there"
        );
        assert_eq!(label(&item("abc", None, None)), "abc");
    }

    #[test]
    fn moving_up_inside_the_window_moves_the_highlight_not_the_list() {
        use crate::ui::theme::{Appearance, ColorMode, palette::terminal_palette};
        let p = terminal_palette(ColorMode::TrueColor, Appearance::Dark);
        let mut panel = SessionsPanel::new(false);
        let items = (0..30)
            .map(|i| item(&format!("s{i}"), Some(&format!("session {i:02}")), None))
            .collect();
        panel.set_items(Ok(items));
        let key = |code| KeyEvent::new(code, Modifiers::NONE);
        let shown = |panel: &SessionsPanel| -> Vec<String> {
            panel
                .render(60, 12, &p)
                .iter()
                .map(|r| {
                    let plain = crate::ui::render::panel::strip_escapes(r);
                    if r.contains("\x1b[30;43m") {
                        plain.replacen("  [Chat] session", "› [Chat] session", 1)
                    } else {
                        plain
                    }
                })
                .filter(|r| r.contains("session "))
                .collect()
        };
        shown(&panel);
        for _ in 0..7 {
            panel.handle_key(key(KeyCode::Down));
        }
        let rows = shown(&panel);
        assert!(
            rows[0].contains("session 03") && rows[4].contains("› [Chat] session 07"),
            "{rows:?}"
        );
        panel.handle_key(key(KeyCode::Up));
        panel.handle_key(key(KeyCode::Up));
        let rows = shown(&panel);
        assert!(
            rows[0].contains("session 03") && rows[2].contains("› [Chat] session 05"),
            "{rows:?}"
        );
        for _ in 0..3 {
            panel.handle_key(key(KeyCode::Up));
        }
        let rows = shown(&panel);
        assert!(rows[0].contains("› [Chat] session 02"), "{rows:?}");
    }

    #[test]
    fn the_first_and_last_sessions_stay_put_under_arrows() {
        let mut panel = SessionsPanel::new(false);
        panel.set_items(Ok(vec![
            item("one", None, Some("alpha topic")),
            item("two", None, Some("beta topic")),
        ]));
        let key = |code| KeyEvent::new(code, Modifiers::NONE);
        assert_eq!(panel.list.selected_id().as_deref(), Some("one"));
        panel.handle_key(key(KeyCode::Up));
        assert_eq!(panel.list.selected_id().as_deref(), Some(LIVE_NOW_ID));
        panel.handle_key(key(KeyCode::Up));
        assert_eq!(panel.list.selected_id().as_deref(), Some(LIVE_NOW_ID));
        panel.handle_key(key(KeyCode::Down));
        assert_eq!(panel.list.selected_id().as_deref(), Some("one"));
        panel.handle_key(key(KeyCode::Down));
        assert_eq!(panel.list.selected_id().as_deref(), Some("two"));
        panel.handle_key(key(KeyCode::Down));
        assert_eq!(panel.list.selected_id().as_deref(), Some("two"));
        panel.handle_key(key(KeyCode::Up));
        assert_eq!(panel.list.selected_id().as_deref(), Some("one"));
        panel.handle_key(key(KeyCode::Up));
        panel.handle_key(key(KeyCode::Up));
        assert_eq!(panel.list.selected_id().as_deref(), Some(LIVE_NOW_ID));
    }

    #[test]
    fn filter_narrows_and_enter_resumes_the_selected_row() {
        let mut panel = SessionsPanel::new(false);
        panel.set_items(Ok(vec![
            item("one", None, Some("alpha topic")),
            item("two", None, Some("beta topic")),
        ]));
        for c in "beta".chars() {
            panel.handle_key(KeyEvent::new(KeyCode::Char(c), Modifiers::NONE));
        }
        match panel.handle_key(KeyEvent::new(KeyCode::Enter, Modifiers::NONE)) {
            Effect::Resume(id) => assert_eq!(id, "two"),
            _ => panic!("expected resume"),
        }
    }

    #[test]
    fn the_cycle_has_two_states_after_every_kind_of_git_answer() {
        let mut panel = SessionsPanel::new(false);
        assert_eq!(ctrl_s(&mut panel), SessionsScope::All);
        assert_eq!(ctrl_s(&mut panel), SessionsScope::Local(None));

        let mut panel = SessionsPanel::new(false);
        panel.repository("/repo", vec!["/repo".to_owned()]);
        assert_eq!(ctrl_s(&mut panel), SessionsScope::All);
        assert_eq!(
            ctrl_s(&mut panel),
            SessionsScope::Local(Some(vec!["/repo".to_owned()]))
        );

        let mut panel = SessionsPanel::new(false);
        let set = vec!["/repo".to_owned(), "/repo-fix".to_owned()];
        panel.repository("/repo", set.clone());
        assert_eq!(ctrl_s(&mut panel), SessionsScope::All);
        assert_eq!(ctrl_s(&mut panel), SessionsScope::Local(Some(set)));

        let mut panel = SessionsPanel::new(false);
        ctrl_s(&mut panel);
        let set = vec!["/repo".to_owned(), "/repo-fix".to_owned()];
        panel.repository("/repo", set.clone());
        assert_eq!(ctrl_s(&mut panel), SessionsScope::Local(Some(set)));
    }

    #[test]
    fn the_title_names_the_repository_however_many_worktrees_git_found() {
        let mut panel = SessionsPanel::new(false);
        assert!(shown(&panel).contains(TITLE_WORKSPACE));
        ctrl_s(&mut panel);
        assert!(shown(&panel).contains(TITLE_ALL));
        ctrl_s(&mut panel);
        assert!(shown(&panel).contains(TITLE_WORKSPACE));

        let mut panel = SessionsPanel::new(false);
        panel.repository("/repo", vec!["/repo".to_owned()]);
        assert!(shown(&panel).contains(TITLE_REPOSITORY));
        ctrl_s(&mut panel);
        assert!(shown(&panel).contains(TITLE_ALL));
        ctrl_s(&mut panel);
        assert!(shown(&panel).contains(TITLE_REPOSITORY));
    }

    #[test]
    fn repository_discovery_replaces_the_page_only_when_the_exact_filter_changes() {
        for (launch, set, reread) in [
            ("/repo", vec!["/repo".to_owned()], false),
            ("/repo/", vec!["/repo".to_owned()], true),
            (
                "/repo",
                vec!["/repo".to_owned(), "/repo-fix".to_owned()],
                true,
            ),
        ] {
            let mut panel = SessionsPanel::new(false);
            panel.paste("Fix");
            panel.refresh();
            let Some(Command::ListSessions {
                id,
                scope: SessionsScope::Local(None),
                ..
            }) = panel.request()
            else {
                panic!("expected the launch workspace page")
            };
            let page = |cursor: &str| {
                Ok((
                    vec![item("a", Some("Fix bug"), None)],
                    Some(cursor.to_owned()),
                ))
            };
            panel.page(&id, true, page("original-cursor"));
            panel.repository(launch, set.clone());
            assert!(shown(&panel).contains(TITLE_REPOSITORY));
            let Some(Command::ListSessions {
                id,
                scope,
                cursor,
                query,
                ..
            }) = panel.request()
            else {
                panic!("expected a catalog read")
            };
            assert_eq!(scope, SessionsScope::Local(Some(set.clone())));
            assert_eq!(query, "Fix");
            assert_eq!(
                cursor.as_deref(),
                if reread {
                    None
                } else {
                    Some("original-cursor")
                }
            );
            if reread {
                panel.page(&id, true, page("resolved-cursor"));
                let Some(Command::ListSessions {
                    scope,
                    cursor,
                    query,
                    ..
                }) = panel.request()
                else {
                    panic!("expected the next page of the resolved workspace")
                };
                assert_eq!(scope, SessionsScope::Local(Some(set)));
                assert_eq!(cursor.as_deref(), Some("resolved-cursor"));
                assert_eq!(query, "Fix");
            }
        }
    }

    #[test]
    fn the_empty_text_keeps_the_workspace_line_while_the_local_scope_lists_it() {
        let mut panel = SessionsPanel::new(false);
        panel.set_items(Ok(Vec::new()));
        assert!(shown(&panel).contains(EMPTY_WORKSPACE));
        panel.repository("/repo", vec!["/repo".to_owned()]);
        assert!(shown(&panel).contains(EMPTY_WORKSPACE));

        let mut all = SessionsPanel::new(false);
        ctrl_s(&mut all);
        all.set_items(Ok(Vec::new()));
        assert!(shown(&all).contains(EMPTY_OTHER));
        assert!(!shown(&all).contains(EMPTY_WORKSPACE));

        let mut several = SessionsPanel::new(false);
        several.repository("/repo", vec!["/repo".to_owned(), "/repo-fix".to_owned()]);
        several.set_items(Ok(Vec::new()));
        assert!(shown(&several).contains(EMPTY_OTHER));
        assert!(!shown(&several).contains(EMPTY_WORKSPACE));
    }

    #[test]
    fn rows_name_their_workspace_only_when_the_local_scope_holds_more_than_one() {
        let rows = || vec![item("a", Some("Fix bug"), None)];
        let workspace = "/work/alpha";

        let mut panel = SessionsPanel::new(false);
        panel.set_items(Ok(rows()));
        assert!(!shown(&panel).contains(workspace));
        panel.repository(workspace, vec![workspace.to_owned()]);
        assert!(!shown(&panel).contains(workspace));

        panel.repository(
            workspace,
            vec![workspace.to_owned(), "/work/beta".to_owned()],
        );
        panel.set_items(Ok(rows()));
        assert!(shown(&panel).contains(workspace));

        let mut all = SessionsPanel::new(false);
        ctrl_s(&mut all);
        all.set_items(Ok(rows()));
        assert!(shown(&all).contains(workspace));
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, Modifiers::NONE)
    }

    fn ctrl(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, Modifiers::CTRL)
    }

    fn two_rows() -> SessionsPanel {
        let mut panel = SessionsPanel::new(false);
        panel.set_items(Ok(vec![
            item("a", Some("Fix bug"), None),
            item("b", Some("Update cache"), None),
        ]));
        panel
    }

    #[test]
    fn the_delete_confirmation_cancels_on_any_key_but_enter() {
        let mut panel = two_rows();
        panel.handle_key(key(KeyCode::Down));
        assert_eq!(panel.handle_key(ctrl(KeyCode::Char('x'))), Effect::None);
        if !shown(&panel).contains("Delete \"Update cache\"? Enter confirm · Esc cancel") {
            panic!("confirmation not shown: {:?}", shown(&panel));
        }

        assert_eq!(panel.handle_key(key(KeyCode::Char('u'))), Effect::None);
        assert!(!shown(&panel).contains("Delete \"Update cache\"?"));
        assert!(shown(&panel).contains("Ctrl+X delete"));
        assert!(panel.list.query().is_empty());

        assert_eq!(panel.handle_key(ctrl(KeyCode::Char('x'))), Effect::None);
        assert_eq!(panel.handle_key(key(KeyCode::Esc)), Effect::None);
        assert!(shown(&panel).contains("Ctrl+X delete"));
        assert_eq!(panel.handle_key(key(KeyCode::Esc)), Effect::Close);

        let mut plain = two_rows();
        plain.handle_key(ctrl(KeyCode::Char('x')));
        assert_eq!(
            plain.handle_key(key(KeyCode::Enter)),
            Effect::DeleteSession {
                session_id: "a".into(),
                name: "Fix bug".into(),
            }
        );
    }

    #[test]
    fn a_list_update_while_the_question_is_open_does_not_retarget_it() {
        let mut panel = two_rows();
        panel.handle_key(ctrl(KeyCode::Char('x')));
        let id = match panel.request() {
            Some(Command::ListSessions { id, .. }) => id,
            _ => panic!("a page is read"),
        };
        panel.page(
            &id,
            true,
            Ok((
                vec![item("b", Some("Update cache"), None), item("c", None, None)],
                None,
            )),
        );
        assert!(shown(&panel).contains("Delete \"Fix bug\"?"));
        assert_eq!(
            panel.handle_key(key(KeyCode::Enter)),
            Effect::DeleteSession {
                session_id: "a".into(),
                name: "Fix bug".into(),
            }
        );

        let mut replaced = two_rows();
        replaced.handle_key(ctrl(KeyCode::Char('x')));
        replaced.set_items(Ok(vec![item("b", Some("Update cache"), None)]));
        assert_eq!(
            replaced.handle_key(key(KeyCode::Enter)),
            Effect::DeleteSession {
                session_id: "a".into(),
                name: "Fix bug".into(),
            }
        );

        let mut scoped = two_rows();
        scoped.handle_key(ctrl(KeyCode::Char('x')));
        scoped.repository(
            "/work/alpha",
            vec!["/work/alpha".to_owned(), "/work/beta".to_owned()],
        );
        assert!(shown(&scoped).contains("Delete \"Fix bug\"?"));
        assert_eq!(
            scoped.handle_key(key(KeyCode::Enter)),
            Effect::DeleteSession {
                session_id: "a".into(),
                name: "Fix bug".into(),
            }
        );
    }

    #[test]
    fn the_reply_drops_the_row_or_keeps_it() {
        let mut panel = two_rows();
        panel.handle_key(ctrl(KeyCode::Char('x')));
        assert_eq!(
            panel.handle_key(key(KeyCode::Enter)),
            Effect::DeleteSession {
                session_id: "a".into(),
                name: "Fix bug".into(),
            }
        );
        assert!(shown(&panel).contains("Fix bug"));
        assert_eq!(panel.handle_key(ctrl(KeyCode::Char('s'))), Effect::None);

        panel.settled("a", &DeleteOutcome::Deleted);
        assert!(!shown(&panel).contains("Fix bug"));
        assert!(shown(&panel).contains("Update cache"));
        assert!(shown(&panel).contains("Ctrl+X delete"));

        panel.handle_key(ctrl(KeyCode::Char('x')));
        assert_eq!(
            panel.handle_key(key(KeyCode::Enter)),
            Effect::DeleteSession {
                session_id: "b".into(),
                name: "Update cache".into(),
            }
        );
        panel.settled("b", &DeleteOutcome::Failed("storage_failed".into()));
        assert!(shown(&panel).contains("Update cache"));
        assert_eq!(panel.handle_key(ctrl(KeyCode::Char('s'))), Effect::Refresh);
    }

    #[test]
    fn esc_leaves_the_picker_while_a_delete_is_in_flight() {
        let mut panel = two_rows();
        panel.handle_key(ctrl(KeyCode::Char('x')));
        assert_eq!(
            panel.handle_key(key(KeyCode::Enter)),
            Effect::DeleteSession {
                session_id: "a".into(),
                name: "Fix bug".into(),
            }
        );
        for pressed in [
            KeyCode::Down,
            KeyCode::Up,
            KeyCode::Enter,
            KeyCode::Char('s'),
        ] {
            assert_eq!(panel.handle_key(key(pressed)), Effect::None, "{pressed:?}");
        }
        assert_eq!(panel.handle_key(ctrl(KeyCode::Char('x'))), Effect::None);
        assert!(shown(&panel).contains("Fix bug"));
        assert_eq!(panel.handle_key(key(KeyCode::Esc)), Effect::Close);
    }

    fn drain_active_request(panel: &mut SessionsPanel) -> String {
        while let Some(command) = panel.request() {
            if let Command::ListActiveSessions { id } = command {
                return id;
            }
        }
        panic!("expected ListActiveSessions command");
    }

    #[test]
    fn live_now_entry_opens_sublist_marks_current_refreshes_and_returns() {
        let now = now_ms();
        let mut panel = SessionsPanel::new(false).with_current_session(Some("s-run".into()));
        let active_id = drain_active_request(&mut panel);
        panel.set_items(Ok(vec![item("s-saved", Some("Saved work"), None)]));
        panel.active_sessions(
            &active_id,
            Ok(vec![
                ActiveSessionItem {
                    id: "s-run".into(),
                    title: Some("Deploy fix".into()),
                    cwd: "/work/app".into(),
                    running: true,
                    updated_at: Some(now),
                },
                ActiveSessionItem {
                    id: "s-idle".into(),
                    title: Some("Review PR".into()),
                    cwd: "/work/lib".into(),
                    running: false,
                    updated_at: Some(now.saturating_sub(120_000)),
                },
            ]),
        );

        let catalog_screen = shown(&panel);
        assert!(catalog_screen.contains("Live now (2)"), "{catalog_screen}");

        panel.handle_key(key(KeyCode::Up));
        assert_eq!(panel.list.selected_id().as_deref(), Some(LIVE_NOW_ID));
        assert_eq!(panel.handle_key(ctrl(KeyCode::Char('x'))), Effect::None);
        assert!(!shown(&panel).contains("Delete"));

        assert_eq!(panel.handle_key(key(KeyCode::Enter)), Effect::None);
        let requery_id = drain_active_request(&mut panel);
        let live_screen = shown(&panel);
        assert!(live_screen.contains("Live now (2)"), "{live_screen}");
        assert!(
            live_screen.contains("Deploy fix (current)"),
            "{live_screen}"
        );
        assert!(live_screen.contains("running"), "{live_screen}");
        assert!(live_screen.contains("Review PR"), "{live_screen}");
        assert!(live_screen.contains("attached"), "{live_screen}");
        assert!(live_screen.contains("Enter attach"), "{live_screen}");

        assert_eq!(panel.handle_key(ctrl(KeyCode::Char('r'))), Effect::Refresh);
        panel.refresh();
        let refresh_id = drain_active_request(&mut panel);
        assert_ne!(refresh_id, requery_id);
        panel.active_sessions(
            &refresh_id,
            Ok(vec![ActiveSessionItem {
                id: "s-idle".into(),
                title: Some("Review PR".into()),
                cwd: "/work/lib".into(),
                running: false,
                updated_at: Some(now),
            }]),
        );
        let refreshed = shown(&panel);
        assert!(refreshed.contains("Live now (1)"), "{refreshed}");
        assert_eq!(
            panel.handle_key(key(KeyCode::Enter)),
            Effect::Resume("s-idle".into())
        );

        assert_eq!(panel.handle_key(key(KeyCode::Esc)), Effect::None);
        let back = shown(&panel);
        assert!(back.contains("Live now (1)"), "{back}");
        assert!(back.contains("Saved work"), "{back}");
    }

    #[test]
    fn live_now_zero_and_unsupported_server_show_empty_states() {
        let mut empty = SessionsPanel::new(false);
        let req = drain_active_request(&mut empty);
        empty.set_items(Ok(Vec::new()));
        empty.active_sessions(&req, Ok(Vec::new()));
        let screen = shown(&empty);
        assert!(screen.contains("Live now (0)"), "{screen}");
        assert!(screen.contains(EMPTY_WORKSPACE), "{screen}");
        empty.handle_key(key(KeyCode::Enter));
        let live_empty = shown(&empty);
        assert!(live_empty.contains("Live now (0)"), "{live_empty}");
        assert!(live_empty.contains(LIVE_EMPTY), "{live_empty}");

        let mut legacy = SessionsPanel::new(false);
        let req = drain_active_request(&mut legacy);
        legacy.set_items(Ok(Vec::new()));
        legacy.active_sessions(&req, Err(ActiveSessionsError::Unsupported));
        let screen = shown(&legacy);
        assert!(screen.contains("Live now"), "{screen}");
        assert!(!screen.contains("Live now ("), "{screen}");
        legacy.handle_key(key(KeyCode::Enter));
        let unsupported = shown(&legacy);
        assert!(unsupported.contains(LIVE_UNAVAILABLE), "{unsupported}");
    }

    #[test]
    fn filter_typing_does_not_requery_active_sessions_until_refresh() {
        let mut panel = SessionsPanel::new(false);
        let initial_catalog_id = match panel.request() {
            Some(Command::ListSessions { id, .. }) => id,
            _ => panic!("expected initial ListSessions"),
        };
        let initial_active_id = match panel.request() {
            Some(Command::ListActiveSessions { id }) => id,
            _ => panic!("expected initial ListActiveSessions"),
        };
        assert!(panel.request().is_none());

        panel.page(
            &initial_catalog_id,
            true,
            Ok((vec![item("s1", Some("Fix parser"), None)], None)),
        );
        panel.active_sessions(&initial_active_id, Ok(Vec::new()));

        for ch in "parser".chars() {
            assert_eq!(panel.handle_key(key(KeyCode::Char(ch))), Effect::None);
            assert!(
                panel.request().is_none(),
                "typing '{ch}' must neither emit ListActiveSessions nor bypass catalog debounce"
            );
        }
        panel.paste(" bug");
        assert!(
            panel.request().is_none(),
            "pasting into filter must not emit ListActiveSessions"
        );

        panel.due = Some(Instant::now());
        assert!(matches!(
            panel.request(),
            Some(Command::ListSessions { ref query, .. }) if query == "parser bug"
        ));
        assert!(
            panel.request().is_none(),
            "debounced filter flush must not emit ListActiveSessions"
        );

        assert_eq!(panel.handle_key(ctrl(KeyCode::Char('r'))), Effect::Refresh);
        panel.refresh();
        assert!(matches!(
            panel.request(),
            Some(Command::ListSessions { .. })
        ));
        assert!(matches!(
            panel.request(),
            Some(Command::ListActiveSessions { .. })
        ));
    }
}
