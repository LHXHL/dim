use super::{
    i18n::{t, tf},
    line_input::LineInput,
    list_panel::{Event, Item, ListPanel},
    prompts::Effect,
    render::panel::bordered,
    terminal::{KeyCode, KeyEvent, Modifiers},
    theme::Palette,
};
use crate::commands::devices::{
    Device, Devices, Directories, MethodState, Overview, OverviewSession, Picker, Prepared,
    ProjectOverview, Session, Target, WorkspaceProject, display_ip, format_tailscale_connect_error,
    link_label, tailscale_method_reason,
};
use std::{future::Future, sync::Arc};
use tokio::sync::oneshot;

const OVERVIEW_PROJECTS_HINT: &str = "Enter open · N new session · Esc back";
const DIRS_HINT: &str = "Enter open · Ctrl+S start here · Esc back";
const DIRS_ROOT_HINT: &str = "Enter open · Esc back";
const LIVE_HINT: &str = "Enter attach · Ctrl+R refresh · Esc back";

enum Page {
    Computers(Vec<Device>),
    Forget {
        identity: String,
        name: String,
    },
    Addresses,
    Add,
    Sessions {
        projects: Vec<WorkspaceProject>,
        sessions: Vec<OverviewSession>,
    },
    Project {
        cwd: String,
        sessions: Vec<OverviewSession>,
    },
    Live(Vec<Session>),
    Directories,
}
enum Field {
    Address(String),
    Code(String),
    Path,
}
enum Reply {
    Known(Picker),
    Found(Picker),
    Forgotten,
    Overview(Arc<Target>, Overview),
    Project(ProjectOverview),
    Live(Vec<Session>),
    Dirs(Directories),
    Opened(Box<Prepared>),
}
struct Pending {
    answer: oneshot::Receiver<crate::Result<Reply>>,
    task: tokio::task::JoinHandle<()>,
    fallback_to_computers: bool,
}
impl Drop for Pending {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(super) struct DevicePanel {
    devices: Devices,
    current: Arc<Target>,
    current_session_id: Option<String>,
    target: Option<Arc<Target>>,
    list: ListPanel,
    page: Page,
    field: Option<(Field, LineInput)>,
    method_states: Vec<MethodState>,
    disconnected: bool,
    remember: bool,
    resume_current: bool,
    pending: Option<Pending>,
    pairing: Option<String>,
    selected_identity: Option<String>,
    directory: Option<Directories>,
    prepared: Option<Prepared>,
    local_return: Option<(String, Option<String>)>,
    reconnect: Option<(String, Option<String>)>,
    error: String,
}

impl DevicePanel {
    pub fn new(
        devices: Devices,
        current: Arc<Target>,
        current_session_id: Option<String>,
        local_return: Option<(String, Option<String>)>,
        reconnect: Option<(String, Option<String>)>,
        disconnected: bool,
    ) -> Self {
        let mut p = Self {
            devices,
            current,
            current_session_id,
            target: None,
            list: ListPanel::new(
                "Computers",
                t("Enter select · Esc back"),
                "Finding computers…",
                "No computers",
                "No matches",
                false,
            )
            .with_inline_rows()
            .with_section_headings()
            .without_filter(),
            page: Page::Computers(Vec::new()),
            field: None,
            method_states: Vec::new(),
            disconnected,
            remember: true,
            resume_current: false,
            pending: None,
            pairing: None,
            selected_identity: None,
            directory: None,
            prepared: None,
            local_return,
            reconnect,
            error: String::new(),
        };
        p.computers();
        p
    }
    fn spawn_request(
        &mut self,
        clear_error: bool,
        fallback_to_computers: bool,
        future: impl Future<Output = crate::Result<Reply>> + Send + 'static,
    ) {
        if clear_error {
            self.error.clear();
        }
        let (tx, answer) = oneshot::channel();
        let task = self.devices.runtime.spawn(async move {
            let _ = tx.send(future.await);
        });
        self.pending = Some(Pending {
            answer,
            task,
            fallback_to_computers,
        });
    }
    fn request(&mut self, future: impl Future<Output = crate::Result<Reply>> + Send + 'static) {
        self.spawn_request(true, false, future);
    }
    fn computers(&mut self) {
        self.pending = None;
        self.resume_current = false;
        self.selected_identity = None;
        self.target = None;
        self.pairing = None;
        self.field = None;
        self.directory = None;
        self.list.set_title(t("Computers"));
        self.list.set_empty_text("No computers");
        self.list.set_notes(Vec::new());
        self.list.set_hint(t("Enter select · Esc back").into());
        self.found(
            Picker {
                devices: vec![],
                methods: vec![],
                method_states: self.method_states.clone(),
            },
            false,
        );
        let devices = self.devices.clone();
        self.request(async move { Ok(Reply::Known(devices.list(false).await?)) });
    }
    fn found(&mut self, picker: Picker, discovered: bool) {
        let method_states = picker.resolved_method_states();
        let found = picker.devices;
        self.method_states = method_states;
        let mut items = Vec::new();
        if self.disconnected && self.current.address.is_some() {
            items.push(Item::new(
                "reconnect",
                tf("Reconnect {name}", &[("name", &self.current.name)]),
                t("Resume this view"),
            ));
        }
        items.push(Item::new(
            "local",
            t("This computer"),
            if self.current.id == "local" {
                t("Current")
            } else {
                ""
            },
        ));
        for device in &found {
            if let Some(first) = device.routes.first() {
                let addr = first.address();
                let mut detail = Vec::new();
                for route in &device.routes {
                    let label = link_label(&route.kind);
                    if !detail.contains(&label) {
                        detail.push(label);
                    }
                }
                let kinds = detail.join(" / ");
                let mut detail = vec![kinds.as_str()];
                if let Some(ip) = device.routes.iter().find_map(|r| display_ip(&r.endpoint)) {
                    detail.push(ip);
                }
                if device.local_pairing {
                    detail.push(t("Remembered"));
                } else if !device.verified {
                    detail.push(t("Pairing required"));
                }
                items.push(Item::new(
                    format!("device:{}", device.identity.as_ref().unwrap_or(&addr)),
                    crate::sanitize::safe_line(&device.label),
                    crate::sanitize::safe_line(&detail.join("  ")),
                ));
            }
        }
        if !self.method_states.is_empty() {
            items.push(Item::new(
                "address",
                t("Add by address…"),
                self.method_states
                    .iter()
                    .map(|method| link_label(&method.id))
                    .collect::<Vec<_>>()
                    .join(" / "),
            ));
        }
        if discovered && found.is_empty() {
            self.list
                .set_notes(empty_computer_notes(&self.method_states));
        } else {
            self.list.set_notes(Vec::new());
        }
        let selected = self.list.selected_id();
        self.list.set_items(Ok(items), selected.as_deref());
        self.page = Page::Computers(found);
    }
    pub fn disconnected(&mut self) {
        self.disconnected = true;
        if let Page::Computers(devices) = &mut self.page {
            let devices = std::mem::take(devices);
            self.found(
                Picker {
                    devices,
                    methods: vec![],
                    method_states: self.method_states.clone(),
                },
                false,
            );
        } else if self
            .target
            .as_ref()
            .is_some_and(|t| t.id == self.current.id)
            && matches!(
                self.page,
                Page::Sessions { .. } | Page::Project { .. } | Page::Live(_) | Page::Directories
            )
        {
            self.computers();
        }
    }
    fn selected_pairing(&self) -> Option<(&str, &str)> {
        let Page::Computers(devices) = &self.page else {
            return None;
        };
        let selected = self.list.selected_id()?;
        let pin = selected.strip_prefix("device:")?;
        devices.iter().filter(|d| d.local_pairing).find_map(|d| {
            let identity = d.identity.as_deref()?;
            (identity == pin).then_some((identity, d.label.as_str()))
        })
    }

    fn select_device(&mut self, key: &str) {
        let Page::Computers(devices) = &self.page else {
            return;
        };
        let Some((device, address)) = devices.iter().find_map(|device| {
            let first = device.routes.first()?;
            let address = first.address();
            (device.identity.as_ref().unwrap_or(&address) == key).then_some((device, address))
        }) else {
            return;
        };
        self.selected_identity = device.identity.clone();
        if device.routes.len() == 1 {
            self.connect(Some(address), String::new());
            return;
        }
        self.pending = None;
        self.error.clear();
        self.list.set_notes(Vec::new());
        self.list.set_title(format!(
            "{} · {}",
            crate::sanitize::safe_line(&device.label),
            t("Addresses")
        ));
        let items = device
            .routes
            .iter()
            .map(|r| {
                let addr = r.address();
                Item::new(
                    format!("remote:{addr}"),
                    link_label(&r.kind),
                    display_ip(&r.endpoint).unwrap_or(""),
                )
            })
            .collect();
        self.list
            .set_items(Ok(items), Some(&format!("remote:{address}")));
        self.page = Page::Addresses;
    }
    fn connect(&mut self, address: Option<String>, code: String) {
        let runtime = self.devices.clone();
        let remember = self.remember;
        let identity = self.selected_identity.clone();
        self.pairing = address.clone();
        self.list.set_hint(t("Connecting…").into());
        let local_return = self.local_return.clone();
        let resume = self.resume_current;
        let disconnected = self.disconnected;
        let view = self.reconnect.clone();
        let current = self.current.clone();
        self.request(async move {
            let target = if !resume
                && !disconnected
                && identity.as_ref() == Some(&current.id)
                && address == current.address
            {
                current.clone()
            } else {
                runtime
                    .connect(address.clone(), code, remember, identity)
                    .await?
            };
            if target.id == current.id
                && (resume || disconnected || target.address != current.address)
                && let Some((cwd, id)) = view
            {
                return Ok(Reply::Opened(Box::new(target.open(cwd, id).await?)));
            }
            if address.is_none()
                && let Some((cwd, id)) = local_return
            {
                return Ok(Reply::Opened(Box::new(target.open(cwd, id).await?)));
            }
            let rows = target.overview().await?;
            Ok(Reply::Overview(target, rows))
        });
    }
    pub fn refuse(&mut self, message: String) {
        self.pending = None;
        self.error = message.clone();
        self.list.set_hint(message);
    }
    pub fn current_sessions(&mut self) {
        let target = self.current.clone();
        self.pairing = None;
        self.list.set_hint(t("Connecting…").into());
        self.request(async move {
            let rows = target.overview().await?;
            Ok(Reply::Overview(target, rows))
        });
    }
    fn directories(&mut self, path: Option<String>) {
        let Some(target) = self.target.clone() else {
            return;
        };
        self.list.set_hint(t("Connecting…").into());
        self.request(async move { Ok(Reply::Dirs(target.directories(path).await?)) });
    }
    fn open_project(&mut self, cwd: String) {
        let Some(target) = self.target.clone() else {
            return;
        };
        self.list.set_hint(t("Connecting…").into());
        self.request(async move { Ok(Reply::Project(target.project_sessions(cwd).await?)) });
    }
    fn open_live(&mut self) {
        let Some(target) = self.target.clone() else {
            return;
        };
        self.list.set_hint(t("Connecting…").into());
        self.request(async move { Ok(Reply::Live(target.active().await?)) });
    }
    fn reload_overview(&mut self) {
        let Some(target) = self.target.clone() else {
            self.computers();
            return;
        };
        self.list.set_hint(t("Connecting…").into());
        self.spawn_request(true, true, async move {
            let rows = target.overview().await?;
            Ok(Reply::Overview(target, rows))
        });
    }
    fn selected_new_session_cwd(&self) -> Option<String> {
        match &self.page {
            Page::Sessions { projects, sessions } => {
                let id = self.list.selected_id()?;
                if let Some(index) = id
                    .strip_prefix("project:")
                    .and_then(|i| i.parse::<usize>().ok())
                {
                    projects.get(index).map(|project| project.cwd.clone())
                } else if let Some(session_id) = id.strip_prefix("session:") {
                    sessions
                        .iter()
                        .find(|session| session.session_id == session_id)
                        .filter(|session| !session.cwd.is_empty())
                        .map(|session| session.cwd.clone())
                } else {
                    None
                }
            }
            Page::Project { cwd, .. } => Some(cwd.clone()),
            _ => None,
        }
    }
    fn sync_sessions_hint(&mut self) {
        if matches!(self.page, Page::Sessions { .. })
            && self.pending.is_none()
            && self.error.is_empty()
        {
            self.list.set_hint(
                if self.selected_new_session_cwd().is_some() {
                    t(OVERVIEW_PROJECTS_HINT)
                } else {
                    t("Enter select · Esc back")
                }
                .into(),
            );
        }
    }
    fn target_display_name(target: &Target) -> &str {
        if target.address.is_some() {
            &target.name
        } else {
            t("This computer")
        }
    }
    fn show_overview(&mut self, target: Arc<Target>, overview: Overview) {
        self.pairing = None;
        self.list.set_empty_text("No computers");
        self.list.set_title(format!(
            "{} · {}",
            Self::target_display_name(&target),
            t("Sessions")
        ));
        let Overview {
            active_count,
            projects,
            sessions,
            recent_error,
        } = overview;
        let now = crate::ui::sessions_panel::now_ms();
        let mut items = Vec::with_capacity(sessions.len() + projects.len() + 4);
        items.push(Item::new(
            "live",
            tf(
                "Live now ({count})",
                &[("count", &active_count.to_string())],
            ),
            "",
        ));
        if !projects.is_empty() {
            items.push(Item::heading(t("PROJECTS")));
            for (index, project) in projects.iter().enumerate() {
                let count = project.visible_session_count();
                let when = crate::ui::sessions_panel::relative_time(project.latest_updated_at, now);
                let detail = if count == 1 {
                    tf("1 session · {time}", &[("time", &when)])
                } else {
                    tf(
                        "{count} sessions · {time}",
                        &[("count", &count.to_string()), ("time", &when)],
                    )
                };
                items.push(Item::new(
                    format!("project:{index}"),
                    crate::sanitize::safe_line(&project.cwd),
                    detail,
                ));
            }
        }
        if !projects.is_empty() || !sessions.is_empty() {
            items.push(Item::heading(t("RECENT SESSIONS")));
        }
        for session in &sessions {
            let label = crate::ui::sessions_panel::session_label(
                session.title.as_deref(),
                session.preview.as_deref(),
                &session.session_id,
            );
            let detail = match session.updated_at {
                Some(updated_at) => format!(
                    "{}  {}",
                    crate::sanitize::safe_line(&session.cwd),
                    crate::ui::sessions_panel::relative_time(updated_at, now)
                ),
                None => crate::sanitize::safe_line(&session.cwd),
            };
            let mut item = Item::new(
                format!("session:{}", session.session_id),
                crate::sanitize::safe_line(&label),
                detail,
            );
            item.active = session.active;
            items.push(item);
        }
        items.push(Item::new("new", t("New session…"), t("Choose a directory")));
        let mut notes = Vec::new();
        if let Some(error) = &recent_error {
            notes.push(tf(
                "Recent sessions unavailable: {error}",
                &[("error", &crate::sanitize::safe_line(error))],
            ));
        } else if sessions.is_empty() && projects.is_empty() {
            notes.push(t("No saved sessions yet.").to_owned());
        }
        self.list.set_notes(notes);
        let first = items
            .iter()
            .find(|item| !item.heading)
            .map(|item| item.id.clone());
        self.list.set_items(Ok(items), first.as_deref());
        self.page = Page::Sessions { projects, sessions };
        self.target = Some(target);
        self.sync_sessions_hint();
    }
    fn show_project(&mut self, project: ProjectOverview) {
        let Some(target) = self.target.as_ref() else {
            return;
        };
        self.list.set_empty_text("No computers");
        self.list.set_title(format!(
            "{} · {}",
            Self::target_display_name(target),
            crate::sanitize::safe_line(&project.cwd)
        ));
        let now = crate::ui::sessions_panel::now_ms();
        let mut items = Vec::with_capacity(project.sessions.len() + 1);
        items.push(Item::new(
            "project-new",
            t("New session in this project"),
            "",
        ));
        for session in &project.sessions {
            let label = crate::ui::sessions_panel::session_label(
                session.title.as_deref(),
                session.preview.as_deref(),
                &session.session_id,
            );
            let detail = session
                .updated_at
                .map(|updated_at| crate::ui::sessions_panel::relative_time(updated_at, now))
                .unwrap_or_default();
            let mut item = Item::new(
                format!("session:{}", session.session_id),
                crate::sanitize::safe_line(&label),
                detail,
            );
            item.active = session.active;
            items.push(item);
        }
        let mut notes = Vec::new();
        if let Some(error) = &project.recent_error {
            notes.push(tf(
                "Recent sessions unavailable: {error}",
                &[("error", &crate::sanitize::safe_line(error))],
            ));
        } else if project.sessions.is_empty() {
            notes.push(t("No saved sessions yet.").to_owned());
        }
        self.list.set_notes(notes);
        self.list.set_hint(t(OVERVIEW_PROJECTS_HINT).into());
        self.list.set_items(Ok(items), Some("project-new"));
        self.page = Page::Project {
            cwd: project.cwd,
            sessions: project.sessions,
        };
    }
    fn show_live(&mut self, sessions: Vec<Session>) {
        let Some(target) = self.target.as_ref() else {
            return;
        };
        let count = sessions.len().to_string();
        self.list.set_title(format!(
            "{} · {}",
            Self::target_display_name(target),
            tf("Live now ({count})", &[("count", &count)])
        ));
        let empty = if target.address.is_some() {
            tf(
                "No sessions are running on {name}.",
                &[("name", &target.name)],
            )
        } else {
            t("No sessions are running on this computer.").to_owned()
        };
        self.list.set_empty_message(empty);
        let now = crate::ui::sessions_panel::now_ms();
        let is_current_target = target.id == self.current.id;
        let items = sessions
            .iter()
            .map(|session| {
                let title = crate::sanitize::safe_line(&crate::ui::sessions_panel::session_label(
                    session.title.as_deref(),
                    None,
                    &session.session_id,
                ));
                let is_current = is_current_target
                    && self.current_session_id.as_deref() == Some(session.session_id.as_str());
                let label = if is_current {
                    format!("{title} {}", t("(current)"))
                } else {
                    title
                };
                let state = if session.running {
                    t("running")
                } else {
                    t("attached")
                };
                let cwd = crate::sanitize::safe_line(&session.cwd);
                let detail = match session.updated_at {
                    Some(updated_at) => format!(
                        "{state} · {cwd} · {}",
                        crate::ui::sessions_panel::relative_time(updated_at, now)
                    ),
                    None => format!("{state} · {cwd}"),
                };
                let mut item = Item::new(format!("live:{}", session.session_id), label, detail);
                item.active = true;
                item
            })
            .collect();
        self.list.set_notes(Vec::new());
        self.list.set_hint(t(LIVE_HINT).into());
        self.list.set_items(Ok(items), None);
        self.page = Page::Live(sessions);
    }
    fn show_dirs(&mut self, dir: Directories) {
        self.list.set_notes(Vec::new());
        self.list.set_empty_text("No computers");
        self.list.set_title(crate::sanitize::safe_line(
            dir.path.as_deref().unwrap_or(t("Drives")),
        ));
        let mut items = Vec::new();
        if let Some(p) = &dir.parent {
            items.push(Item::new(format!("dir:{p}"), "../", t("Parent")));
        }
        for child in &dir.directories {
            items.push(Item::new(
                format!("dir:{}", child.path),
                crate::sanitize::safe_line(&child.name),
                "",
            ));
        }
        items.push(Item::new("path", t("Enter a path…"), ""));
        let can_start_here = dir.path.as_deref().is_some_and(|p| !p.is_empty());
        self.list.set_hint(
            if can_start_here {
                t(DIRS_HINT)
            } else {
                t(DIRS_ROOT_HINT)
            }
            .into(),
        );
        self.list.set_items(Ok(items), None);
        self.page = Page::Directories;
        self.directory = Some(dir);
    }
    fn open(&mut self, cwd: String, session: Option<String>) {
        let Some(target) = self.target.clone() else {
            return;
        };
        self.list.set_hint(t("Connecting…").into());
        self.request(async move {
            let cwd = if session.is_none() {
                target
                    .directories(Some(cwd))
                    .await?
                    .path
                    .ok_or(t("Choose a directory"))?
            } else {
                cwd
            };
            Ok(Reply::Opened(Box::new(target.open(cwd, session).await?)))
        });
    }
    pub fn focus(&mut self, view: Prepared, line: String) {
        self.request(async move { Ok(Reply::Opened(Box::new(view.focus(line).await?))) });
    }

    pub fn poll(&mut self) -> bool {
        let Some(pending) = &mut self.pending else {
            return false;
        };
        let reply = match pending.answer.try_recv() {
            Ok(r) => r,
            Err(oneshot::error::TryRecvError::Empty) => return false,
            Err(_) => Err("Connection request ended".into()),
        };
        let fallback_to_computers = pending.fallback_to_computers;
        self.pending = None;
        self.list.set_hint(t("Enter select · Esc back").into());
        match reply {
            Ok(Reply::Known(rows)) => {
                self.found(rows, false);
                if !self.error.is_empty() {
                    self.list.set_hint(self.error.clone());
                }
                let devices = self.devices.clone();
                self.spawn_request(false, false, async move {
                    Ok(Reply::Found(devices.list(true).await?))
                });
            }
            Ok(Reply::Found(rows)) => {
                self.found(rows, true);
                if !self.error.is_empty() {
                    self.list.set_hint(self.error.clone());
                }
            }
            Ok(Reply::Forgotten) => self.computers(),
            Ok(Reply::Overview(target, overview)) => self.show_overview(target, overview),
            Ok(Reply::Project(project)) => self.show_project(project),
            Ok(Reply::Live(sessions)) => self.show_live(sessions),
            Ok(Reply::Dirs(dir)) => self.show_dirs(dir),
            Ok(Reply::Opened(view)) => self.prepared = Some(*view),
            Err(err) => {
                let raw = err.to_string();
                let address = self.pairing.take();
                let msg = if let Some(address) = address {
                    if err.is::<crate::commands::devices::Pairing>() {
                        self.field = Some((Field::Code(address), LineInput::new("")));
                        crate::sanitize::safe_line(t(&raw))
                    } else if address.starts_with("tailscale://") {
                        let reason = err
                            .downcast_ref::<crate::commands::devices::TunnelError>()
                            .and_then(|err| err.reason.as_deref());
                        format_tailscale_connect_error(reason, &raw)
                    } else {
                        crate::sanitize::safe_line(t(&raw))
                    }
                } else {
                    crate::sanitize::safe_line(t(&raw))
                };
                if fallback_to_computers {
                    self.computers();
                }
                self.error = msg;
                self.list.set_hint(self.error.clone());
            }
        }
        true
    }
    pub fn take_open(&mut self) -> Option<Prepared> {
        self.prepared.take()
    }
    pub fn key(&mut self, key: KeyEvent) -> Effect {
        if let Some((field, input)) = &mut self.field {
            match key.code {
                KeyCode::Esc => {
                    self.field = None;
                    self.error.clear();
                    self.pairing = None;
                    if matches!(self.page, Page::Computers(_)) {
                        self.computers();
                    }
                }
                KeyCode::Tab if matches!(field, Field::Code(_)) => self.remember = !self.remember,
                KeyCode::Enter => {
                    let (field, input) = self.field.take().unwrap();
                    let text = input.text().trim().to_owned();
                    if !text.is_empty() {
                        match field {
                            Field::Address(kind) => {
                                self.connect(Some(format!("{kind}://{text}")), String::new())
                            }
                            Field::Code(a) => self.connect(Some(a), text),
                            Field::Path => self.directories(Some(text)),
                        }
                    }
                }
                _ => {
                    input.handle_key(key);
                }
            }
            return Effect::None;
        }
        if let Page::Forget { identity, .. } = &self.page {
            if self.pending.is_some() {
                return Effect::None;
            }
            match key.code {
                KeyCode::Char('y') => {
                    let identity = identity.clone();
                    let devices = self.devices.clone();
                    self.request(async move {
                        devices.forget(&identity).await?;
                        Ok(Reply::Forgotten)
                    });
                }
                KeyCode::Char('n') | KeyCode::Enter | KeyCode::Esc => self.computers(),
                _ => {}
            }
            return Effect::None;
        }
        if key.code == KeyCode::Char('x')
            && key.mods.contains(Modifiers::CTRL)
            && let Some((pin, name)) = self.selected_pairing()
        {
            self.page = Page::Forget {
                identity: pin.to_owned(),
                name: crate::sanitize::safe_line(name),
            };
            self.pending = None;
            self.error.clear();
            return Effect::None;
        }
        if key.code == KeyCode::Char('s')
            && key.mods.contains(Modifiers::CTRL)
            && matches!(self.page, Page::Directories)
        {
            if self.pending.is_none()
                && let Some(path) = self
                    .directory
                    .as_ref()
                    .and_then(|d| d.path.as_deref())
                    .filter(|p| !p.is_empty())
            {
                self.open(path.to_owned(), None);
            }
            return Effect::None;
        }
        if key.code == KeyCode::Char('r')
            && key.mods.contains(Modifiers::CTRL)
            && matches!(self.page, Page::Live(_))
        {
            if self.pending.is_none() {
                self.open_live();
            }
            return Effect::None;
        }
        if matches!(key.code, KeyCode::Char('n' | 'N'))
            && !key.mods.contains(Modifiers::CTRL)
            && !key.mods.contains(Modifiers::ALT)
            && let Some(cwd) = self.selected_new_session_cwd()
        {
            self.open(cwd, None);
            return Effect::None;
        }
        if key.code == KeyCode::Esc {
            let reloading_overview = self
                .pending
                .as_ref()
                .is_some_and(|pending| pending.fallback_to_computers);
            self.pending = None;
            match self.page {
                Page::Computers(_) => return Effect::Close,
                Page::Forget { .. } | Page::Add | Page::Addresses | Page::Sessions { .. } => {
                    self.computers()
                }
                Page::Directories | Page::Project { .. } | Page::Live(_) => {
                    if reloading_overview {
                        self.computers();
                    } else {
                        self.reload_overview();
                    }
                }
            }
            return Effect::None;
        }
        if let Event::Pick { id, .. } = self.list.handle_key(key) {
            self.resume_current = id == "reconnect";
            match id.as_str() {
                "local" => self.connect(None, String::new()),
                "reconnect" => {
                    self.selected_identity = Some(self.current.id.clone());
                    self.connect(self.current.address.clone(), String::new());
                }
                "address" => {
                    self.selected_identity = None;
                    self.pending = None;
                    self.error.clear();
                    self.list.set_notes(Vec::new());
                    let kinds = self
                        .method_states
                        .iter()
                        .map(|method| {
                            let detail = if method.available {
                                String::new()
                            } else {
                                method
                                    .reason
                                    .as_deref()
                                    .map(tailscale_method_reason)
                                    .unwrap_or_default()
                            };
                            Item::new(
                                format!("method:{}", method.id),
                                link_label(&method.id),
                                detail,
                            )
                        })
                        .collect();
                    self.list.set_title(t("Connection method"));
                    let first = self
                        .method_states
                        .first()
                        .map(|method| format!("method:{}", method.id));
                    self.list.set_items(Ok(kinds), first.as_deref());
                    self.page = Page::Add;
                }
                _ if id.starts_with("method:") => {
                    self.field = Some((
                        Field::Address(id["method:".len()..].into()),
                        LineInput::new(""),
                    ));
                }
                "live" => self.open_live(),
                "project-new" => {
                    if let Page::Project { cwd, .. } = &self.page {
                        let cwd = cwd.clone();
                        self.open(cwd, None);
                    }
                }
                "new" => self.directories(None),
                "path" => self.field = Some((Field::Path, LineInput::new(""))),
                _ => {
                    if let Some(a) = id.strip_prefix("device:") {
                        self.select_device(a);
                    } else if let Some(a) = id.strip_prefix("remote:") {
                        self.connect(Some(a.into()), String::new());
                    } else if let Some(index) = id
                        .strip_prefix("project:")
                        .and_then(|index| index.parse::<usize>().ok())
                        && let Page::Sessions { projects, .. } = &self.page
                        && let Some(project) = projects.get(index)
                    {
                        let cwd = project.cwd.clone();
                        self.open_project(cwd);
                    } else if let Some(session_id) = id.strip_prefix("session:") {
                        let cwd = match &self.page {
                            Page::Sessions { sessions, .. } | Page::Project { sessions, .. } => {
                                sessions
                                    .iter()
                                    .find(|s| s.session_id == session_id)
                                    .map(|s| s.cwd.clone())
                            }
                            _ => None,
                        };
                        if let Some(cwd) = cwd {
                            self.open(cwd, Some(session_id.into()));
                        }
                    } else if let Some(session_id) = id.strip_prefix("live:")
                        && let Page::Live(sessions) = &self.page
                        && let Some(session) = sessions.iter().find(|s| s.session_id == session_id)
                    {
                        self.open(session.cwd.clone(), Some(session.session_id.clone()));
                    } else if let Some(p) = id.strip_prefix("dir:") {
                        self.directories((!p.is_empty()).then(|| p.to_owned()));
                    }
                }
            }
        }
        self.sync_sessions_hint();
        Effect::None
    }
    pub fn paste(&mut self, text: &str) {
        if let Some((_, input)) = &mut self.field {
            input.paste(text)
        } else {
            self.list.paste(text)
        }
    }
    pub fn render(&self, width: usize, rows: usize, p: &Palette) -> Vec<String> {
        let Some((field, input)) = &self.field else {
            if let Page::Forget { name, .. } = &self.page {
                return bordered(
                    &[
                        tf("Forget the saved pairing for {name}?", &[("name", name)]),
                        self.error.clone(),
                    ],
                    width,
                    None,
                    &p.border,
                    Some(t("Computers")),
                    Some(t("y confirm · Enter/Esc cancel")),
                );
            }
            if self.selected_pairing().is_some() {
                return self.list.render_with_footer(
                    width,
                    rows,
                    p,
                    &[t("Ctrl+X forget pairing").into()],
                );
            }
            if matches!(self.page, Page::Addresses)
                && let Some(item) = self.list.selected_item()
            {
                let safe = &item.detail;
                let inner = width.saturating_sub(4).max(1);
                if crate::ui::render::panel::visible_width(safe) + 4 > inner {
                    return self.list.render_with_footer(
                        width,
                        rows,
                        p,
                        &crate::ui::text::wrap_cells(safe, inner),
                    );
                }
            }
            return self.list.render(width, rows, p);
        };
        let (title, shown) = match field {
            Field::Address(kind) if kind == "tailscale" => {
                ("Tailscale · MagicDNS / IPv4", input.text().into())
            }
            Field::Address(_) => (t("Computer address"), input.text().into()),
            Field::Path => (t("Directory path"), input.text().into()),
            Field::Code(_) => (t("Pairing code"), "*".repeat(input.text().chars().count())),
        };
        let mut lines = vec![crate::sanitize::safe_line(&shown)];
        if matches!(field, Field::Code(_)) {
            lines.push(format!(
                "[{}] {}   {}",
                if self.remember { "x" } else { " " },
                t("Remember on this computer"),
                t("Tab toggle")
            ));
        }
        if !self.error.is_empty() {
            lines.push(self.error.clone());
        }
        bordered(
            &lines,
            width,
            None,
            &p.border,
            Some(title),
            Some(t("Enter confirm · Esc back")),
        )
    }
}

fn empty_computer_notes(method_states: &[MethodState]) -> Vec<String> {
    let mut notes = vec![
        t("No other computers found.").to_owned(),
        t("Other computer: enable sharing (dimcode share enable). LAN discovery uses mDNS on the same network. For Tailscale, run dimcode share method tailscale on, dimcode share tailscale allow <node|tag>, and tag the host with tag:dim-share.").to_owned(),
    ];
    if let Some(tailscale) = method_states.iter().find(|method| method.id == "tailscale") {
        let local_note = if tailscale.available {
            t(
                "This computer: Tailscale is ready; peers need tag:dim-share in ACLs for discovery, or use Add by address….",
            )
        } else {
            match tailscale.reason.as_deref() {
                Some("tailscaled-unavailable") => t(
                    "This computer: start Tailscale (tailscaled) to discover or reach Tailscale computers.",
                ),
                Some("tailnet-not-ready") => t(
                    "This computer: sign in to Tailscale (tailscale up) to discover or reach Tailscale computers.",
                ),
                Some("node-key-expired") => {
                    t("This computer: renew the expired Tailscale node key (tailscale up).")
                }
                Some("tsnet-auth-required") => t(
                    "This computer: set TS_AUTHKEY to enroll the embedded Tailscale node, or switch backend to system.",
                ),
                _ => t(
                    "This computer: start Tailscale (tailscaled) to discover or reach Tailscale computers.",
                ),
            }
        };
        notes.push(local_note.to_owned());
    }
    notes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::Options;
    use crate::commands::devices::{Directory, WorkspaceProject};
    use crate::ui::render::panel::strip_escapes;
    use crate::ui::theme::{Appearance, ColorMode, palette::terminal_palette};
    use std::path::PathBuf;

    fn panel_and_target(
        address: Option<&str>,
        current_session_id: Option<&str>,
    ) -> (
        tempfile::TempDir,
        tokio::runtime::Runtime,
        DevicePanel,
        Arc<Target>,
    ) {
        let home = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _guard = runtime.enter();
        let options = Options::parse(
            [
                "--home".to_owned(),
                home.path().to_str().unwrap().to_owned(),
            ]
            .into_iter(),
        )
        .unwrap();
        let devices = Devices::new(options.clone());
        let target = Target::for_test(
            if address.is_some() {
                "OfficeFixture".into()
            } else {
                "This computer".into()
            },
            if address.is_some() {
                "remote-1".into()
            } else {
                "local".into()
            },
            address.map(str::to_owned),
            options.clone(),
            dim_client::ConnectionConfig {
                endpoint: home.path().join("nonexistent.sock"),
                server: dim_client::Server {
                    program: PathBuf::from("dim-app-server"),
                    embedded: false,
                },
                profile: None,
                client_kind: "cli",
                client_name: "dimcode",
                protocol_version: 3,
            },
            runtime.handle().clone(),
        );
        let mut panel = DevicePanel::new(
            devices,
            target.clone(),
            current_session_id.map(str::to_owned),
            None,
            None,
            false,
        );
        panel.pending = None;
        panel.target = Some(target.clone());
        (home, runtime, panel, target)
    }

    fn render_plain(panel: &DevicePanel, width: usize, rows: usize) -> String {
        let palette = terminal_palette(ColorMode::TrueColor, Appearance::Dark);
        panel
            .render(width, rows, &palette)
            .iter()
            .map(|row| strip_escapes(row))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, Modifiers::NONE)
    }

    fn ctrl(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, Modifiers::CTRL)
    }

    #[test]
    fn remote_sessions_overview_renders_live_projects_and_recent_sections() {
        let now = crate::ui::sessions_panel::now_ms();
        let (_home, _rt, mut panel, target) = panel_and_target(Some("tailscale://office"), None);
        panel.show_overview(
            target,
            Overview {
                active_count: 1,
                projects: vec![
                    WorkspaceProject {
                        cwd: "/srv/alpha/service".into(),
                        session_count: 3,
                        non_acp_session_count: Some(3),
                        latest_updated_at: now,
                    },
                    WorkspaceProject {
                        cwd: "/srv/beta/service".into(),
                        session_count: 1,
                        non_acp_session_count: Some(1),
                        latest_updated_at: now.saturating_sub(120_000),
                    },
                ],
                sessions: vec![OverviewSession {
                    session_id: "s1".into(),
                    title: Some("Fix parser".into()),
                    preview: None,
                    cwd: "/srv/alpha/service".into(),
                    updated_at: Some(now),
                    active: true,
                }],
                recent_error: None,
            },
        );
        let screen = render_plain(&panel, 100, 24);
        assert!(screen.contains("OfficeFixture · Sessions"), "{screen}");
        assert!(screen.contains("Live now (1)"), "{screen}");
        assert!(screen.contains("PROJECTS"), "{screen}");
        assert!(screen.contains("/srv/alpha/service"), "{screen}");
        assert!(screen.contains("3 sessions"), "{screen}");
        assert!(screen.contains("/srv/beta/service"), "{screen}");
        assert!(screen.contains("1 session"), "{screen}");
        assert!(screen.contains("RECENT SESSIONS"), "{screen}");
        assert!(screen.contains("Fix parser"), "{screen}");
        assert!(screen.contains("●"), "{screen}");
        assert!(screen.contains("New session…"), "{screen}");
        assert!(
            !screen.contains("N new session"),
            "Live now selection must not advertise N new session: {screen}"
        );
        panel.key(key(KeyCode::Char('n')));
        assert!(panel.pending.is_none(), "N on Live now row must be a no-op");

        panel.key(key(KeyCode::Down));
        assert_eq!(panel.list.selected_id().as_deref(), Some("project:0"));
        let project_screen = render_plain(&panel, 100, 24);
        assert!(
            project_screen.contains("N new session"),
            "project selection advertises N new session: {project_screen}"
        );
        panel.key(key(KeyCode::Char('n')));
        assert!(
            panel.pending.is_some(),
            "N on a project starts a new session"
        );
        panel.pending = None;
        panel.sync_sessions_hint();

        panel.key(key(KeyCode::Down));
        assert_eq!(panel.list.selected_id().as_deref(), Some("project:1"));
        panel.key(key(KeyCode::Down));
        assert_eq!(panel.list.selected_id().as_deref(), Some("session:s1"));
        let session_screen = render_plain(&panel, 100, 24);
        assert!(
            session_screen.contains("N new session"),
            "session selection advertises N new session: {session_screen}"
        );
        panel.key(key(KeyCode::Char('N')));
        assert!(
            panel.pending.is_some(),
            "N on a session starts a new session in that session's project"
        );
        panel.pending = None;
        panel.sync_sessions_hint();

        panel.key(key(KeyCode::Down));
        assert_eq!(panel.list.selected_id().as_deref(), Some("new"));
        let new_screen = render_plain(&panel, 100, 24);
        assert!(
            !new_screen.contains("N new session"),
            "New session… row must not advertise N new session: {new_screen}"
        );
        panel.key(key(KeyCode::Char('n')));
        assert!(
            panel.pending.is_none(),
            "N on New session… row must be a no-op"
        );
    }

    #[test]
    fn remote_sessions_degrades_cleanly_without_projects_or_sessions() {
        let (_home, _rt, mut panel, target) = panel_and_target(Some("lan://127.0.0.1:7443"), None);
        panel.show_overview(
            target,
            Overview {
                active_count: 0,
                projects: Vec::new(),
                sessions: Vec::new(),
                recent_error: None,
            },
        );
        let screen = render_plain(&panel, 100, 20);
        assert!(screen.contains("Live now (0)"), "{screen}");
        assert!(!screen.contains("PROJECTS"), "{screen}");
        assert!(!screen.contains("RECENT SESSIONS"), "{screen}");
        assert!(screen.contains("New session…"), "{screen}");
        assert!(screen.contains("No saved sessions yet."), "{screen}");
    }

    #[test]
    fn project_page_shows_fixed_new_action_and_supports_n_and_esc() {
        let now = crate::ui::sessions_panel::now_ms();
        let (_home, _rt, mut panel, _target) = panel_and_target(Some("tailscale://office"), None);
        panel.show_project(ProjectOverview {
            cwd: "/srv/alpha".into(),
            sessions: vec![OverviewSession {
                session_id: "s9".into(),
                title: Some("Refactor transport".into()),
                preview: None,
                cwd: "/srv/alpha".into(),
                updated_at: Some(now),
                active: true,
            }],
            recent_error: None,
        });
        let screen = render_plain(&panel, 100, 20);
        assert!(screen.contains("OfficeFixture · /srv/alpha"), "{screen}");
        assert!(screen.contains("New session in this project"), "{screen}");
        assert!(screen.contains("Refactor transport"), "{screen}");
        assert!(
            screen.contains("Enter open · N new session · Esc back"),
            "{screen}"
        );

        panel.key(key(KeyCode::Char('N')));
        assert!(
            panel.pending.is_some(),
            "N on project page starts a new session"
        );
        panel.pending = None;

        panel.key(key(KeyCode::Esc));
        assert!(
            panel.pending.is_some(),
            "Esc returns to device Sessions overview"
        );
    }

    #[test]
    fn path_picker_uses_ctrl_s_and_disables_it_at_drive_root() {
        let (_home, _rt, mut panel, _target) = panel_and_target(Some("lan://127.0.0.1:7443"), None);
        panel.show_dirs(Directories {
            path: Some("/srv/project".into()),
            parent: Some("/srv".into()),
            directories: vec![Directory {
                name: "crates".into(),
                path: "/srv/project/crates".into(),
            }],
        });
        let screen = render_plain(&panel, 100, 18);
        assert!(screen.contains("/srv/project"), "{screen}");
        assert!(screen.contains("crates"), "{screen}");
        assert!(screen.contains("Enter a path…"), "{screen}");
        assert!(!screen.contains("Start a session here"), "{screen}");
        assert!(
            screen.contains("Enter open · Ctrl+S start here · Esc back"),
            "{screen}"
        );
        panel.key(ctrl(KeyCode::Char('s')));
        assert!(
            panel.pending.is_some(),
            "Ctrl+S starts a session in directory.path"
        );
        panel.pending = None;

        panel.show_dirs(Directories {
            path: None,
            parent: None,
            directories: vec![Directory {
                name: "C:\\".into(),
                path: "C:\\".into(),
            }],
        });
        let drives = render_plain(&panel, 100, 18);
        assert!(drives.contains("Drives"), "{drives}");
        assert!(!drives.contains("Ctrl+S start here"), "{drives}");
        assert!(drives.contains("Enter open · Esc back"), "{drives}");
        panel.key(ctrl(KeyCode::Char('s')));
        assert!(
            panel.pending.is_none(),
            "Ctrl+S must be disabled at drive root"
        );
    }

    #[test]
    fn computers_empty_state_and_add_by_address_annotate_tailscale() {
        let (_home, _rt, mut panel, _target) = panel_and_target(None, None);
        panel.found(
            Picker {
                devices: Vec::new(),
                methods: vec!["lan".into(), "tailscale".into()],
                method_states: vec![
                    MethodState {
                        id: "lan".into(),
                        available: true,
                        reason: None,
                    },
                    MethodState {
                        id: "tailscale".into(),
                        available: false,
                        reason: Some("tailscaled-unavailable".into()),
                    },
                ],
            },
            true,
        );
        let screen = render_plain(&panel, 110, 26);
        assert!(screen.contains("No other computers found."), "{screen}");
        assert!(screen.contains("tag:dim-share"), "{screen}");
        assert!(screen.contains("tailscaled"), "{screen}");
        assert!(screen.contains("LAN / Tailscale"), "{screen}");

        panel.key(key(KeyCode::End));
        panel.key(key(KeyCode::Enter));
        let methods = render_plain(&panel, 100, 18);
        assert!(methods.contains("Connection method"), "{methods}");
        assert!(methods.contains("Tailscale"), "{methods}");
        assert!(methods.contains("Tailscale is not running"), "{methods}");
    }

    #[test]
    fn remote_live_now_shows_states_current_marker_empty_state_and_refresh() {
        let now = crate::ui::sessions_panel::now_ms();
        let (_home, _rt, mut panel, _target) =
            panel_and_target(Some("tailscale://office"), Some("s-running"));
        panel.show_live(vec![
            Session {
                session_id: "s-running".into(),
                title: Some("Build release".into()),
                cwd: "/srv/dim".into(),
                running: true,
                updated_at: Some(now),
            },
            Session {
                session_id: "s-attached".into(),
                title: Some("Docs".into()),
                cwd: "/srv/docs".into(),
                running: false,
                updated_at: Some(now.saturating_sub(60_000)),
            },
        ]);
        let screen = render_plain(&panel, 110, 20);
        assert!(screen.contains("OfficeFixture · Live now (2)"), "{screen}");
        assert!(screen.contains("Build release (current)"), "{screen}");
        assert!(screen.contains("running · /srv/dim"), "{screen}");
        assert!(screen.contains("Docs"), "{screen}");
        assert!(screen.contains("attached · /srv/docs"), "{screen}");
        assert!(
            screen.contains("Enter attach · Ctrl+R refresh · Esc back"),
            "{screen}"
        );

        panel.key(ctrl(KeyCode::Char('r')));
        assert!(
            panel.pending.is_some(),
            "Ctrl+R refreshes remote active sessions"
        );
        panel.pending = None;

        panel.show_live(Vec::new());
        let empty = render_plain(&panel, 110, 18);
        assert!(empty.contains("OfficeFixture · Live now (0)"), "{empty}");
        assert!(
            empty.contains("No sessions are running on OfficeFixture."),
            "{empty}"
        );

        panel.key(key(KeyCode::Esc));
        assert!(
            panel.pending.is_some(),
            "Esc returns to device Sessions overview"
        );
    }

    #[test]
    fn tailscale_connect_failure_surfaces_side_attributed_guidance() {
        let (_home, rt, mut panel, _target) = panel_and_target(None, None);
        let _guard = rt.enter();
        let (tx, rx) = oneshot::channel();
        panel.pairing = Some("tailscale://office.ts.net".into());
        panel.pending = Some(Pending {
            answer: rx,
            task: rt.handle().spawn(async {}),
            fallback_to_computers: false,
        });
        tx.send(Err(Box::new(crate::commands::devices::TunnelError {
            message: "Tailscale link: ECONNREFUSED".into(),
            reason: Some("tailscale-unreachable".into()),
        })))
        .ok();
        assert!(panel.poll());
        assert!(
            panel.error.starts_with("Other computer:"),
            "{}",
            panel.error
        );
        assert!(
            panel.error.contains("dimcode share tailscale allow"),
            "{}",
            panel.error
        );
    }

    #[test]
    fn esc_from_remote_subpages_falls_back_to_computers_when_overview_fails() {
        for subpage in ["project", "live", "directories"] {
            let (_home, rt, mut panel, _target) =
                panel_and_target(Some("tailscale://office"), None);
            let _guard = rt.enter();
            match subpage {
                "project" => panel.show_project(ProjectOverview {
                    cwd: "/srv/alpha".into(),
                    sessions: Vec::new(),
                    recent_error: None,
                }),
                "live" => panel.show_live(Vec::new()),
                "directories" => panel.show_dirs(Directories {
                    path: Some("/srv/alpha".into()),
                    parent: Some("/srv".into()),
                    directories: Vec::new(),
                }),
                _ => unreachable!(),
            }

            assert_eq!(panel.key(key(KeyCode::Esc)), Effect::None);
            assert!(
                panel
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.fallback_to_computers),
                "{subpage}: Esc should queue overview reload with Computers fallback"
            );

            let (tx, rx) = oneshot::channel();
            panel.pending = Some(Pending {
                answer: rx,
                task: rt.handle().spawn(async {}),
                fallback_to_computers: true,
            });
            tx.send(Err("remote disconnected".into())).ok();
            assert!(panel.poll());
            assert!(
                matches!(panel.page, Page::Computers(_)),
                "{subpage}: failed Esc overview reload must fall back to Computers"
            );
            assert!(panel.target.is_none());
            assert_eq!(panel.error, "remote disconnected");
            let screen = render_plain(&panel, 100, 18);
            assert!(screen.contains("Computers"), "{subpage}: {screen}");
            assert!(
                screen.contains("remote disconnected"),
                "{subpage}: {screen}"
            );
            assert_eq!(
                panel.key(key(KeyCode::Esc)),
                Effect::Close,
                "{subpage}: Esc from Computers closes the panel without trapping"
            );
        }

        let (_home, rt, mut panel, _target) = panel_and_target(Some("tailscale://office"), None);
        let _guard = rt.enter();
        panel.show_project(ProjectOverview {
            cwd: "/srv/alpha".into(),
            sessions: Vec::new(),
            recent_error: None,
        });
        assert_eq!(panel.key(key(KeyCode::Esc)), Effect::None);
        assert!(panel.pending.is_some());
        assert_eq!(panel.key(key(KeyCode::Esc)), Effect::None);
        assert!(
            matches!(panel.page, Page::Computers(_)),
            "second Esc while overview reload is pending falls back to Computers immediately"
        );
    }
}
