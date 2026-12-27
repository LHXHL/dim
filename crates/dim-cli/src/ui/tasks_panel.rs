use crate::model::session::MemberContext;
use crate::model::view::{
    MemberConversationState, MemberTarget, RowKind, TaskKind, TaskOutcome, TaskOutputState,
    TaskTarget, TaskView, ViewSnapshot, WorkflowAction, WorkflowInventory, WorkflowView,
};
use crate::sanitize::safe;
use crate::ui::i18n::t;
use crate::ui::list_panel::{Event, Item, ListPanel};
use crate::ui::prompts::Effect;
use crate::ui::render::markdown::MarkdownRenderer;
use crate::ui::render::panel::{bordered, key_hints};
use crate::ui::rows::title_plain;
use crate::ui::terminal::{KeyCode, KeyEvent, Modifiers};
use crate::ui::text::{truncate_cells, wrap_cells};
use crate::ui::theme::Palette;
use crate::ui::theme::ansi::fg;
use crate::ui::transcript::block::{opens_group, project_row};
use crate::ui::transcript::tool_group::Detail as ToolDetail;
use crate::wire::usage::format_tokens;
use crate::wire::{ActivityState, ReportState, WorkflowState};
use dim_agent_types::ROOT_BRANCH_ID;
use std::cell::Cell;

const HINT: &str = "Enter details · x stop selected · Ctrl+X stop all · Esc close";

pub struct TasksPanel {
    session_id: String,
    pub projection_id: u64,
    history_incomplete: bool,
    workflow_incomplete: bool,
    workflow_control: bool,
    gone: bool,
    updated_second: u64,
    list: ListPanel,
    tasks: Vec<TaskView>,
    detail: Option<Box<Detail>>,
    from_card: bool,
}

struct Detail {
    task: TaskView,
    body: DetailBody,
    scroll: Cell<usize>,
    page: Cell<usize>,
}

enum DetailBody {
    Command {
        text: String,
        state: TaskOutputState,
    },
    Member {
        snapshot: Box<ViewSnapshot>,
        state: MemberConversationState,
        model: Option<String>,
        context: Option<MemberContext>,
    },
    Result,
    Workflow,
}

impl TasksPanel {
    pub fn new(snapshot: &ViewSnapshot, preselect: Option<&str>) -> Self {
        let mut panel = Self {
            session_id: snapshot.session_id.clone(),
            projection_id: snapshot.projection_id,
            history_incomplete: false,
            workflow_incomplete: false,
            workflow_control: false,
            gone: false,
            updated_second: 0,
            list: ListPanel::new(
                "Background tasks",
                HINT,
                "",
                "Nothing runs in the background.",
                "No matching tasks.",
                false,
            ),
            tasks: Vec::new(),
            detail: None,
            from_card: false,
        };
        panel.update_tasks(snapshot, preselect);
        panel
    }

    pub fn set_tasks(&mut self, snapshot: &ViewSnapshot) {
        let selected = self.list.selected_id();
        self.update_tasks(snapshot, selected.as_deref());
    }

    fn update_tasks(&mut self, snapshot: &ViewSnapshot, preselect: Option<&str>) {
        self.tasks = snapshot.tasks.clone();
        self.history_incomplete =
            snapshot.task_history_loading != 0 || !snapshot.task_history_errors.is_empty();
        self.workflow_incomplete = matches!(snapshot.workflow, WorkflowInventory::Failed { .. });
        self.workflow_control = snapshot.workflow_control;
        let mut items = Vec::new();
        if snapshot.task_history_loading != 0 {
            let mut item = Item::heading(t("Loading branch history... Stop-all unavailable"));
            item.sticky = true;
            items.push(item);
        }
        for error in &snapshot.task_history_errors {
            let mut item = Item::heading(format!(
                "{}: {}",
                t("Branch history failed; reopen to retry"),
                safe(error)
            ));
            item.sticky = true;
            items.push(item);
        }
        let workflow = match &snapshot.workflow {
            WorkflowInventory::Absent | WorkflowInventory::Ready => None,
            WorkflowInventory::Failed {
                error,
                observed: true,
            } => Some(format!(
                "{}: {}",
                t("Workflow: last observed; refresh failed, reopen to retry"),
                safe(error)
            )),
            WorkflowInventory::Failed {
                error,
                observed: false,
            } => Some(format!(
                "{}: {}",
                t("Workflow runs unavailable; reopen to retry"),
                safe(error)
            )),
        };
        let gone = self
            .gone
            .then(|| t("The selected Workflow run is no longer available").to_owned());
        for text in workflow.into_iter().chain(gone) {
            let mut item = Item::heading(text);
            item.sticky = true;
            items.push(item);
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        self.updated_second = now / 1000;
        items.extend(self.tasks.iter().map(|task| {
            let kind = match &task.kind {
                TaskKind::Command(_) => t("command"),
                TaskKind::Member(_) => t("agent"),
                TaskKind::Workflow(_) => t("workflow"),
            };
            let mut status = task
                .finished
                .as_ref()
                .map_or_else(
                    || match &task.kind {
                        TaskKind::Member(MemberTarget::Starting) => t("Starting"),
                        TaskKind::Workflow(view) => match view.pending {
                            Some(action) => t(action.pending()),
                            None => t(workflow_state(view.run.state)),
                        },
                        _ => t("Running"),
                    },
                    |finish| t(finish.status),
                )
                .to_owned();
            if let TaskKind::Workflow(view) = &task.kind
                && view.unavailable
            {
                status = format!("{status} · {}", t("last observed"));
            }
            let elapsed = task
                .finished
                .as_ref()
                .map_or(now, |finish| finish.at)
                .saturating_sub(task.started_at)
                / 1000;
            let exit = task
                .finished
                .as_ref()
                .and_then(|finish| finish.exit_code)
                .map_or(String::new(), |code| format!(" · exit {code}"));
            let agent = task
                .agent
                .as_deref()
                .map_or(String::new(), |name| format!(" · {}", safe(name)));
            Item::new(
                task.id.clone(),
                safe(&task.label),
                format!("{kind}{agent} · {status} · {elapsed}s{exit}"),
            )
        }));
        self.list.set_items(Ok(items), preselect);
        if let Some(detail) = &self.detail
            && matches!(detail.body, DetailBody::Workflow)
            && !self
                .tasks
                .iter()
                .any(|task| matches!(task.kind, TaskKind::Workflow(_)) && task.id == detail.task.id)
        {
            self.detail = None;
            self.gone = true;
            self.set_tasks(snapshot);
            return;
        }
        if let Some(detail) = &mut self.detail
            && let Some(task) = self.tasks.iter().find(|task| {
                task.id == detail.task.id
                    && (task.branch_id == detail.task.branch_id
                        || matches!(task.kind, TaskKind::Workflow(_)))
            })
        {
            detail.task = task.clone();
            if let DetailBody::Command { text, state } = &mut detail.body
                && let Some(finish) = &task.finished
            {
                *text = finish.text.clone();
                *state = TaskOutputState::Finished {
                    status: finish.status,
                    outcome: finish.outcome,
                };
            }
        }
    }

    pub fn tick(&mut self, snapshot: &ViewSnapshot) -> bool {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if now != self.updated_second && self.tasks.iter().any(|task| task.finished.is_none()) {
            self.set_tasks(snapshot);
            true
        } else {
            false
        }
    }

    fn stop(&self, task: &TaskView) -> Effect {
        if task.finished.is_some() {
            return Effect::None;
        }
        match &task.kind {
            TaskKind::Command(target) => Effect::StopTask {
                session_id: self.session_id.clone(),
                projection_id: self.projection_id,
                target: target.clone(),
            },
            TaskKind::Member(MemberTarget::Session(member_id)) => Effect::StopMember {
                session_id: self.session_id.clone(),
                projection_id: self.projection_id,
                member_id: member_id.clone(),
            },
            TaskKind::Member(MemberTarget::Starting) => {
                Effect::Notice(t("Agent is starting; no member Session to stop yet").into())
            }
            TaskKind::Member(MemberTarget::Provider) => Effect::Notice(
                t("Provider members are controlled by the leader; no stop here").into(),
            ),
            TaskKind::Workflow(view) => {
                match self.workflow_controllable(view, WorkflowAction::Stop) {
                    Ok(()) => Effect::WorkflowControl {
                        session_id: self.session_id.clone(),
                        projection_id: self.projection_id,
                        run_id: view.run.run_id.clone(),
                        action: WorkflowAction::Stop,
                    },
                    Err(Some(notice)) => Effect::Notice(notice.into()),
                    Err(None) => Effect::None,
                }
            }
        }
    }

    fn workflow_controllable(
        &self,
        view: &WorkflowView,
        action: WorkflowAction,
    ) -> Result<(), Option<&'static str>> {
        if !self.workflow_control {
            return Err(Some(t("Workflow stop unavailable")));
        }
        let allows = match action {
            WorkflowAction::Pause => view.run.state == WorkflowState::Running,
            WorkflowAction::Resume => view.run.state == WorkflowState::Paused,
            WorkflowAction::Stop => view.run.state.unfinished(),
        };
        if allows && view.pending.is_none() {
            Ok(())
        } else {
            Err(None)
        }
    }

    fn workflow_key(&self, task: &TaskView, key: KeyEvent) -> Option<Effect> {
        let TaskKind::Workflow(view) = &task.kind else {
            return None;
        };
        if key.mods != Modifiers::NONE {
            return None;
        }
        let action = match key.code {
            KeyCode::Char('p') => WorkflowAction::Pause,
            KeyCode::Char('r') => WorkflowAction::Resume,
            KeyCode::Char('x') => WorkflowAction::Stop,
            _ => return None,
        };
        Some(match self.workflow_controllable(view, action) {
            Ok(()) => Effect::WorkflowControl {
                session_id: self.session_id.clone(),
                projection_id: self.projection_id,
                run_id: view.run.run_id.clone(),
                action,
            },
            Err(Some(notice)) => Effect::Notice(notice.into()),
            Err(None) => Effect::None,
        })
    }

    pub fn paste(&mut self, text: &str) {
        if self.detail.is_none() {
            self.list.paste(text);
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Effect {
        self.gone = false;
        if let Some(detail) = &self.detail {
            let task = detail.task.clone();
            if matches!(task.kind, TaskKind::Workflow(_))
                && let Some(effect) = self.workflow_key(&task, key)
            {
                return effect;
            }
            if key.code == KeyCode::Char('x') && key.mods == Modifiers::NONE {
                if matches!(
                    &detail.body,
                    DetailBody::Member {
                        state: MemberConversationState::Closed,
                        ..
                    }
                ) || task.finished.is_some()
                {
                    return Effect::None;
                }
                return self.stop(&task);
            }
            match key.code {
                KeyCode::Esc if self.from_card => return Effect::Close,
                KeyCode::Esc => self.detail = None,
                KeyCode::Up => detail.scroll.set(detail.scroll.get().saturating_add(1)),
                KeyCode::Down => detail.scroll.set(detail.scroll.get().saturating_sub(1)),
                KeyCode::PageUp => detail
                    .scroll
                    .set(detail.scroll.get().saturating_add(detail.page.get())),
                KeyCode::PageDown => detail
                    .scroll
                    .set(detail.scroll.get().saturating_sub(detail.page.get())),
                KeyCode::Home => detail.scroll.set(usize::MAX),
                KeyCode::End => detail.scroll.set(0),
                _ => {}
            }
            return Effect::None;
        }
        if key.code == KeyCode::Char('x') && key.mods == Modifiers::CTRL {
            return if self.history_incomplete {
                Effect::Notice(t("Branch history is incomplete; stop-all unavailable").into())
            } else if self.workflow_incomplete {
                Effect::Notice(t("Workflow inventory is incomplete; stop-all unavailable").into())
            } else {
                Effect::StopTasks {
                    session_id: self.session_id.clone(),
                    projection_id: self.projection_id,
                }
            };
        }
        if matches!(
            key.code,
            KeyCode::Char('x') | KeyCode::Char('p') | KeyCode::Char('r')
        ) && key.mods == Modifiers::NONE
            && self.list.filter_is_empty()
            && let Some(id) = self.list.selected_id()
            && let Some(task) = self.tasks.iter().find(|task| task.id == id)
        {
            if let Some(effect) = self.workflow_key(task, key) {
                return effect;
            }
            if key.code == KeyCode::Char('x') {
                return self.stop(task);
            }
        }
        match self.list.handle_key(key) {
            Event::None | Event::Refresh => Effect::None,
            Event::Close => Effect::Close,
            Event::Pick { id, .. } => {
                let Some(task) = self.tasks.iter().find(|task| task.id == id).cloned() else {
                    return Effect::None;
                };
                self.open(task)
            }
        }
    }

    pub fn open_card(&mut self, task: TaskView) -> Effect {
        self.from_card = true;
        self.open(task)
    }

    fn open(&mut self, task: TaskView) -> Effect {
        let body = match &task.kind {
            TaskKind::Command(_) => DetailBody::Command {
                text: task
                    .finished
                    .as_ref()
                    .map_or(String::new(), |finish| finish.text.clone()),
                state: task
                    .finished
                    .as_ref()
                    .map_or(TaskOutputState::Loading, |finish| {
                        TaskOutputState::Finished {
                            status: finish.status,
                            outcome: finish.outcome,
                        }
                    }),
            },
            TaskKind::Member(MemberTarget::Session(_)) => DetailBody::Member {
                snapshot: Box::default(),
                state: MemberConversationState::Loading,
                model: None,
                context: None,
            },
            TaskKind::Member(_) if task.finished.is_some() => DetailBody::Result,
            TaskKind::Member(MemberTarget::Starting) => {
                return Effect::Notice(
                    t("Agent is starting; no member Session to stop yet").into(),
                );
            }
            TaskKind::Member(MemberTarget::Provider) => {
                return Effect::Notice(
                    t("Provider members have no conversation to open here").into(),
                );
            }
            TaskKind::Workflow(_) => DetailBody::Workflow,
        };
        self.detail = Some(Box::new(Detail {
            task,
            body,
            scroll: Cell::new(0),
            page: Cell::new(1),
        }));
        Effect::None
    }

    pub fn cursor(&self, width: usize) -> Option<(usize, usize)> {
        if self.detail.is_some() {
            None
        } else {
            self.list.cursor(width)
        }
    }

    pub fn output_target(&self) -> Option<&TaskTarget> {
        let detail = self.detail.as_ref()?;
        match (&detail.task.kind, &detail.body) {
            (TaskKind::Command(target), DetailBody::Command { state, .. })
                if !matches!(state, TaskOutputState::Finished { .. }) =>
            {
                Some(target)
            }
            _ => None,
        }
    }

    pub fn member_target(&self) -> Option<(&str, TaskTarget)> {
        let detail = self.detail.as_ref()?;
        match (&detail.task.kind, &detail.body) {
            (TaskKind::Member(MemberTarget::Session(id)), DetailBody::Member { .. }) => Some((
                id,
                TaskTarget {
                    branch_id: detail.task.branch_id.clone(),
                    task_id: detail.task.id.clone(),
                },
            )),
            _ => None,
        }
    }

    pub fn compaction_targets(&self) -> Vec<crate::model::view::CompactionTarget> {
        let Some(detail) = &self.detail else {
            return Vec::new();
        };
        let (
            TaskKind::Member(MemberTarget::Session(session_id)),
            DetailBody::Member { snapshot, .. },
        ) = (&detail.task.kind, &detail.body)
        else {
            return Vec::new();
        };
        snapshot
            .rows
            .iter()
            .filter_map(|row| {
                let detail = row.compaction.as_ref()?.detail.as_ref()?;
                Some(crate::model::view::CompactionTarget {
                    session_id: session_id.clone(),
                    branch_id: ROOT_BRANCH_ID.into(),
                    event_id: detail.event_id.clone(),
                    sequence: detail.sequence,
                    inherited: false,
                })
            })
            .collect()
    }

    pub fn output(&mut self, target: &TaskTarget, text: Option<String>, state: TaskOutputState) {
        if let Some(Detail {
            task:
                TaskView {
                    kind: TaskKind::Command(at),
                    ..
                },
            body:
                DetailBody::Command {
                    text: current,
                    state: status,
                },
            ..
        }) = self.detail.as_deref_mut()
            && at == target
        {
            if let Some(text) = text {
                *current = text;
            }
            *status = state;
        }
    }

    pub fn member(
        &mut self,
        session_id: &str,
        snapshot: Box<ViewSnapshot>,
        state: MemberConversationState,
        model: Option<String>,
        context: Option<MemberContext>,
    ) {
        if let Some(Detail {
            task:
                TaskView {
                    kind: TaskKind::Member(MemberTarget::Session(id)),
                    ..
                },
            body:
                DetailBody::Member {
                    snapshot: current,
                    state: status,
                    model: observed,
                    context: usage,
                },
            ..
        }) = self.detail.as_deref_mut()
            && id == session_id
        {
            *current = snapshot;
            *status = state;
            *observed = model;
            *usage = context;
        }
    }

    pub fn render(
        &self,
        width: usize,
        rows: usize,
        p: &Palette,
        markdown: &MarkdownRenderer,
        issuer: Option<&str>,
    ) -> Vec<String> {
        let Some(detail) = &self.detail else {
            return self.list.render(width, rows, p);
        };
        let inner = width.saturating_sub(4).max(1);
        let mut content = Vec::new();
        let mut lines = Vec::new();
        let back =
            |list: &'static str, card: &'static str| if self.from_card { card } else { list };
        let mut hint = back("Esc back", "Esc close");
        let mut title = safe(&detail.task.label);
        if let Some(agent) = &detail.task.agent {
            title.push_str(&format!(" · {}", safe(agent)));
        }
        match &detail.body {
            DetailBody::Command { text, state } => {
                let (status, color) = match state {
                    TaskOutputState::Loading | TaskOutputState::Live => (
                        t("Tail preview - last 2,000 lines / 50 KiB").to_owned(),
                        &p.muted,
                    ),
                    TaskOutputState::Unavailable => {
                        (t("Live output unavailable").to_owned(), &p.muted)
                    }
                    TaskOutputState::Unsupported => (
                        t("Live output unavailable in this profile").to_owned(),
                        &p.muted,
                    ),
                    TaskOutputState::ReadError(error) => (
                        format!("{}: {}", t("Output read failed"), safe(error)),
                        &p.danger,
                    ),
                    TaskOutputState::Finished { status, outcome } => (
                        t(status).to_owned(),
                        if *outcome == TaskOutcome::Failed {
                            &p.danger
                        } else {
                            &p.muted
                        },
                    ),
                };
                content.push(fg(&truncate_cells(&status, inner), color));
                if let Some(command) = &detail.task.command {
                    lines.extend(
                        wrap_cells(&safe(command), inner)
                            .into_iter()
                            .map(|line| fg(&line, &p.muted)),
                    );
                    lines.push(String::new());
                }
                let text = if text.is_empty() {
                    match state {
                        TaskOutputState::Loading => t("Loading output..."),
                        TaskOutputState::Live => t("No output yet"),
                        _ => "",
                    }
                } else {
                    text
                };
                lines.extend(
                    wrap_cells(&safe(text), inner)
                        .into_iter()
                        .map(|line| fg(&line, &p.text)),
                );
                if detail.task.finished.is_none() {
                    hint = back("x stop command · Esc back", "x stop command · Esc close");
                }
            }
            DetailBody::Member {
                snapshot,
                state,
                model,
                context,
            } => {
                title = format!("{} - {}", title, t("read-only"));
                let TaskKind::Member(MemberTarget::Session(id)) = &detail.task.kind else {
                    unreachable!("member detail has a delivered identity")
                };
                content.push(fg(
                    &truncate_cells(&format!("{}: {}", t("Member Session"), safe(id)), inner),
                    &p.muted,
                ));
                let model = model
                    .as_deref()
                    .map_or_else(|| t("No model observed").to_owned(), safe);
                content.push(fg(
                    &truncate_cells(&format!("{}: {model}", t("Member model")), inner),
                    &p.muted,
                ));
                if let Some(context) = context {
                    content.push(member_usage(*context, inner, p));
                }
                let status = match state {
                    MemberConversationState::Loading => t("Loading conversation...").to_owned(),
                    MemberConversationState::Live if snapshot.rows.is_empty() => {
                        t("No conversation yet").to_owned()
                    }
                    MemberConversationState::Live if snapshot.running => t("Running").to_owned(),
                    MemberConversationState::Live => t("Observing conversation").to_owned(),
                    MemberConversationState::ReadError(error) => {
                        format!("{}: {}", t("Conversation unavailable"), safe(error))
                    }
                    MemberConversationState::Closed => t("Session closed").to_owned(),
                };
                content.push(fg(
                    &truncate_cells(&status, inner),
                    if matches!(state, MemberConversationState::ReadError(_)) {
                        &p.danger
                    } else {
                        &p.muted
                    },
                ));
                lines.push(fg(t("Member conversation"), &p.muted));
                for (index, row) in snapshot.rows.iter().enumerate() {
                    if row.kind == RowKind::ToolCall && !opens_group(&snapshot.rows, index) {
                        continue;
                    }
                    let block = project_row(&snapshot.rows, index, ToolDetail::Expanded, issuer);
                    lines.extend(crate::ui::transcript::blocks::render_block(
                        &block, inner, p, markdown, false,
                    ));
                    lines.push(String::new());
                }
                if let Some(finish) = &detail.task.finished {
                    lines.push(fg(
                        &format!("{}: {}", t("Delegation result"), t(finish.status)),
                        &p.muted,
                    ));
                    lines.extend(
                        wrap_cells(&safe(&finish.text), inner)
                            .into_iter()
                            .map(|line| fg(&line, &p.text)),
                    );
                    lines.push(String::new());
                }
                if detail.task.finished.is_none()
                    && !matches!(state, MemberConversationState::Closed)
                {
                    hint = "x interrupt member · Esc back";
                }
            }
            DetailBody::Workflow => {
                let TaskKind::Workflow(view) = &detail.task.kind else {
                    unreachable!("workflow detail has a run")
                };
                title = format!("{title} - {}", t("workflow"));
                let state = view.pending.map_or_else(
                    || t(workflow_state(view.run.state)),
                    |action| t(action.pending()),
                );
                content.extend(
                    wrap_cells(
                        &format!("{}: {} · {}", t("Run"), safe(&view.run.run_id), state,),
                        inner,
                    )
                    .into_iter()
                    .map(|line| fg(&line, &p.muted)),
                );
                if view.unavailable {
                    content.push(fg(
                        &truncate_cells(t("Run no longer available; last observed record"), inner),
                        &p.danger,
                    ));
                }
                lines.extend(workflow_lines(view, inner, p));
                let pause = self
                    .workflow_controllable(view, WorkflowAction::Pause)
                    .is_ok();
                let resume = self
                    .workflow_controllable(view, WorkflowAction::Resume)
                    .is_ok();
                let stop = self
                    .workflow_controllable(view, WorkflowAction::Stop)
                    .is_ok();
                hint = if pause || resume || stop {
                    back(
                        "p pause · r resume · x stop workflow · Esc back",
                        "p pause · r resume · x stop workflow · Esc close",
                    )
                } else {
                    back("Esc back", "Esc close")
                };
            }
            DetailBody::Result => {
                let finish = detail
                    .task
                    .finished
                    .as_ref()
                    .expect("a delivery result is terminal");
                title = format!("{}: {title}", t("Delegation result"));
                content.push(fg(
                    t(finish.status),
                    if finish.failed() { &p.danger } else { &p.muted },
                ));
                lines.extend(
                    wrap_cells(&safe(&finish.text), inner)
                        .into_iter()
                        .map(|line| fg(&line, &p.text)),
                );
            }
        }
        let page = rows.saturating_sub(content.len() + 2).max(1);
        detail.page.set(page);
        let scroll = detail.scroll.get().min(lines.len().saturating_sub(page));
        detail.scroll.set(scroll);
        let end = lines.len().saturating_sub(scroll);
        content.extend(lines[end.saturating_sub(page)..end].iter().cloned());
        bordered(
            &content,
            width,
            Some(rows),
            &p.border,
            Some(&title_plain(&title, inner, p)),
            Some(&key_hints(t(hint), p)),
        )
    }
}

impl TasksPanel {
    pub fn shows_list(&self) -> bool {
        self.detail.is_none()
    }

    pub fn mouse_item(&self, row: usize) -> Option<(std::ops::Range<usize>, String)> {
        self.shows_list()
            .then(|| self.list.mouse_item(row))
            .flatten()
            .and_then(|(cells, id)| {
                self.tasks
                    .iter()
                    .find(|task| task.id == id)
                    .filter(|task| {
                        task.finished.is_some()
                            || !matches!(
                                task.kind,
                                TaskKind::Member(MemberTarget::Starting | MemberTarget::Provider)
                            )
                    })
                    .map(|task| {
                        (
                            cells,
                            format!(
                                "{}/{}/{}/{}",
                                self.session_id, self.projection_id, task.branch_id, id
                            ),
                        )
                    })
            })
    }

    pub fn select_mouse_item(&mut self, row: usize) -> bool {
        self.shows_list() && self.list.select_mouse_item(row)
    }

    pub fn shows_member(&self) -> bool {
        matches!(
            self.detail.as_deref(),
            Some(Detail {
                body: DetailBody::Member { .. },
                ..
            })
        )
    }

    pub fn member_snapshot(&self) -> Option<&ViewSnapshot> {
        match &self.detail.as_deref()?.body {
            DetailBody::Member { snapshot, .. } => Some(snapshot),
            _ => None,
        }
    }

    pub fn member_chrome(&self, width: usize, p: &Palette) -> (String, Vec<String>) {
        let Some(Detail {
            task,
            body:
                DetailBody::Member {
                    snapshot,
                    state,
                    model,
                    context,
                },
            ..
        }) = self.detail.as_deref()
        else {
            unreachable!("shows_member")
        };
        let content = width.saturating_sub(2).max(1);
        let stoppable =
            task.finished.is_none() && !matches!(state, MemberConversationState::Closed);
        let status = match (state, &task.finished) {
            (MemberConversationState::ReadError(error), _) => {
                format!("{}: {}", t("Conversation unavailable"), safe(error))
            }
            (MemberConversationState::Closed, _) => t("Session closed").to_owned(),
            (_, Some(finish)) => t(finish.status).to_owned(),
            (MemberConversationState::Loading, None) => t("Loading conversation...").to_owned(),
            (MemberConversationState::Live, None) if snapshot.running => t("Running").to_owned(),
            (MemberConversationState::Live, None) => t("Observing conversation").to_owned(),
        };
        let agent = task.agent.as_deref().map_or_else(String::new, safe);
        let model = model
            .as_deref()
            .map_or_else(|| t("No model observed").to_owned(), safe);
        let note = if stoppable {
            t("Read-only: you can watch this agent or stop it.")
        } else {
            t("Read-only: this agent has finished.")
        };
        let keys = if stoppable {
            t("Esc back · x stop agent · ↑↓ PgUp PgDn scroll · Home/End jump")
        } else {
            t("Esc back · ↑↓ PgUp PgDn scroll · Home/End jump")
        };
        let mut rows = Vec::new();
        if let Some(context) = context {
            rows.push(member_usage(*context, content, p));
        }
        rows.push(fg(&truncate_cells(note, content), &p.muted));
        rows.push(key_hints(&truncate_cells(keys, content), p));
        let bar = bordered(
            &rows,
            width,
            None,
            &p.border,
            Some(&title_plain(&format!("{agent} · {model}"), content, p)),
            Some(&fg(&truncate_cells(&status, content), &p.muted)),
        );
        let mut title = safe(&task.label);
        if !agent.is_empty() {
            title.push_str(&format!(" · {agent}"));
        }
        title.push_str(&format!(" · {}", t("read-only")));
        (title, bar)
    }
}

fn member_usage(context: MemberContext, width: usize, p: &Palette) -> String {
    let mut color = &p.muted;
    let label = match context {
        MemberContext::Reading(reading) => {
            let mut label = format!(
                "{} {} / {} ({}%)",
                t("Context"),
                format_tokens(reading.input as f64),
                format_tokens(reading.window as f64),
                u128::from(reading.input) * 100 / u128::from(reading.window)
            );
            if reading.near_threshold() {
                color = &p.warning;
                label.push_str(" · ");
                label.push_str(t("near the compaction threshold"));
            }
            label
        }
        MemberContext::Unanswered => t("Context unavailable until the model answers").into(),
        MemberContext::Waiting => t("Context available after the next model request").into(),
        MemberContext::Unavailable => t("Context usage unavailable").into(),
    };
    fg(&truncate_cells(&label, width), color)
}

fn workflow_state(state: WorkflowState) -> &'static str {
    match state {
        WorkflowState::Running => "Running",
        WorkflowState::Paused => "Paused",
        WorkflowState::Stopping => "Stopping",
        WorkflowState::Stopped => "Stopped",
        WorkflowState::Failed => "Failed",
        WorkflowState::Completed => "Completed",
    }
}

fn activity_state(state: ActivityState) -> &'static str {
    match state {
        ActivityState::Queued => "queued",
        ActivityState::Running => "running",
        ActivityState::Completed => "completed",
        ActivityState::Failed => "failed",
        ActivityState::Cancelled => "cancelled",
        ActivityState::Lost => "lost",
    }
}

fn report_state(state: ReportState) -> &'static str {
    match state {
        ReportState::None => "none",
        ReportState::Pending => "pending",
        ReportState::Delivered => "delivered",
        ReportState::Undeliverable => "undeliverable",
    }
}

fn workflow_lines(view: &WorkflowView, width: usize, p: &Palette) -> Vec<String> {
    let text = |text: &str| {
        wrap_cells(&safe(text), width)
            .into_iter()
            .map(|line| fg(&line, &p.text))
    };
    let mut lines = vec![fg(
        &truncate_cells(
            &format!(
                "{} {}/{}",
                t("Activities"),
                view.activities.len(),
                view.activities_total
            ),
            width,
        ),
        &p.muted,
    )];
    for activity in &view.activities {
        let label = activity
            .label
            .as_deref()
            .or(activity.phase.as_deref())
            .unwrap_or("-");
        lines.extend(text(&format!(
            "{}  {}  {}  {}  {}",
            activity.call_index,
            activity.attempt,
            label,
            t(activity_state(activity.state)),
            activity.session_id.as_deref().unwrap_or("-"),
        )));
    }
    if view.activities_truncated {
        lines.push(fg(
            &truncate_cells(t("Only the first page of activities is shown"), width),
            &p.muted,
        ));
    }
    for activity in &view.activities {
        if activity.output_preview.is_empty() && activity.error.is_none() {
            continue;
        }
        let label = activity
            .label
            .as_deref()
            .or(activity.phase.as_deref())
            .map_or_else(|| activity.call_index.to_string(), str::to_owned);
        lines.push(String::new());
        lines.push(fg(
            &truncate_cells(&format!("{} {}", safe(&label), t("result")), width),
            &p.muted,
        ));
        if !activity.output_preview.is_empty() {
            lines.extend(text(&activity.output_preview));
        }
        if let Some(error) = &activity.error {
            lines.extend(text(&format!("{}: {}", error.code, error.message)));
        }
    }
    lines.push(String::new());
    lines.push(fg(t("Final result"), &p.muted));
    match &view.run.result {
        Some(result) => {
            lines.extend(text(&result.preview));
            if result.truncated {
                lines.push(fg(
                    &truncate_cells(
                        t("The preview is cut; the run archive holds the whole result"),
                        width,
                    ),
                    &p.muted,
                ));
            }
        }
        None => lines.push(fg(t("No result yet"), &p.muted)),
    }
    lines.push(String::new());
    lines.extend(text(&format!(
        "{}: {}",
        t("Report"),
        t(report_state(view.run.report.state))
    )));
    if let Some(error) = &view.run.error {
        lines.extend(text(&format!("{}: {}", error.code, error.message)));
    }
    lines
}
