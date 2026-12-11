use crate::model::session::{Command, DeleteOutcome, SessionItem, SessionsScope, stored_title};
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
const TITLE_WORKSPACE: &str = "Sessions · This workspace";
const TITLE_REPOSITORY: &str = "Sessions · This repository";
const TITLE_ALL: &str = "Sessions · All workspaces";
const EMPTY_WORKSPACE: &str = "No saved sessions in this workspace. Ctrl+S shows more.";
const EMPTY_OTHER: &str = "No saved sessions yet.";

struct DeleteTarget {
    id: String,
    name: String,
}

pub struct SessionsPanel {
    pub(super) id: uuid::Uuid,
    list: ListPanel,
    request_id: Option<String>,
    paged: Option<bool>,
    due: Option<Instant>,
    append: bool,
    next_cursor: Option<String>,
    show_acp: bool,
    scope: SessionsScope,
    repository: Option<Vec<String>>,
    names: std::collections::HashMap<String, (String, bool)>,
    confirming: Option<DeleteTarget>,
    busy: bool,
}

impl SessionsPanel {
    pub fn new(show_acp: bool) -> Self {
        Self {
            id: uuid::Uuid::new_v4(),
            request_id: None,
            paged: None,
            due: Some(Instant::now()),
            append: false,
            next_cursor: None,
            show_acp,
            scope: SessionsScope::Local(None),
            repository: None,
            names: std::collections::HashMap::new(),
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

    pub fn set_items(&mut self, items: Result<Vec<SessionItem>, String>) {
        if self.paged.is_none() {
            self.paged = Some(false);
        }
        let workspaces = self.names_workspaces();
        let rows = match items {
            Ok(items) => {
                self.names = item_names(&items);
                Ok(session_rows(items, workspaces))
            }
            Err(error) => Err(error),
        };
        self.list.set_items(rows, None);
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
                let rows = session_rows(items, self.names_workspaces());
                if self.append {
                    self.names.extend(names);
                    self.list.append_items(rows);
                } else {
                    let selected = self.list.selected_id();
                    self.names = names;
                    self.list.set_items(Ok(rows), selected.as_deref());
                }
            }
            Err(error) => self.set_items(Err(error)),
        }
    }

    pub fn request(&mut self) -> Option<Command> {
        let reset = self.due.is_some_and(|due| Instant::now() >= due);
        if self.due.is_some() && !reset {
            return None;
        }
        if !reset
            && (self.request_id.is_some() || !self.list.near_end() || self.next_cursor.is_none())
        {
            return None;
        }
        self.due = None;
        self.append = !reset;
        let id = uuid::Uuid::new_v4().to_string();
        self.request_id = Some(id.clone());
        Some(Command::ListSessions {
            id,
            query: self.list.query().trim().to_owned(),
            cursor: if reset { None } else { self.next_cursor.take() },
            show_acp: self.show_acp,
            scope: self.scope.clone(),
        })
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
        }
        self.repository = Some(workspaces);
    }

    pub fn refresh(&mut self) {
        self.drop_page();
        self.list.loading();
    }

    fn drop_page(&mut self) {
        self.request_id = None;
        self.next_cursor = None;
        self.due = Some(Instant::now());
    }

    fn filter_changed(&mut self) {
        if self.paged != Some(false) {
            self.refresh();
            self.due = Some(Instant::now() + Duration::from_millis(150));
        }
    }

    pub fn paste(&mut self, text: &str) {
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
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Effect {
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
        self.list.set_notes(Vec::new());
        if key.code == KeyCode::Char('x') && key.mods.contains(Modifiers::CTRL) {
            return match self.list.selected_id() {
                Some(id) => {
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
                None => Effect::None,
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
        self.list.cursor(width)
    }

    pub fn mouse_item(&self, row: usize) -> Option<(std::ops::Range<usize>, String)> {
        if self.busy || self.confirming.is_some() {
            return None;
        }
        self.list
            .mouse_item(row)
            .filter(|(_, id)| self.names.get(id).is_some_and(|(_, closed)| !closed))
            .map(|(cells, id)| (cells, format!("{}/{}", self.id, id)))
    }

    pub fn select_mouse_item(&mut self, row: usize) -> bool {
        self.mouse_item(row).is_some() && self.list.select_mouse_item(row)
    }

    pub fn render(&self, width: usize, rows: usize, p: &Palette) -> Vec<String> {
        self.list.render(width, rows, p)
    }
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
        panel.handle_key(key(KeyCode::Up));
        assert_eq!(panel.list.selected_id().as_deref(), Some("one"));
        panel.handle_key(key(KeyCode::Down));
        assert_eq!(panel.list.selected_id().as_deref(), Some("two"));
        panel.handle_key(key(KeyCode::Down));
        assert_eq!(panel.list.selected_id().as_deref(), Some("two"));
        panel.handle_key(key(KeyCode::Up));
        panel.handle_key(key(KeyCode::Up));
        assert_eq!(panel.list.selected_id().as_deref(), Some("one"));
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
}
