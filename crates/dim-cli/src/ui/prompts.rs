use std::{cell::Cell, collections::BTreeMap};

use crate::model::question::{Answer, Call, Question};
use crate::model::session::PromptField;
use dim_agent_types::ROOT_BRANCH_ID;
use serde_json::Value;

use crate::ui::i18n::{t, tf};
use crate::ui::line_input::LineInput;
use crate::ui::render::panel::{
    IDLE_MARKER, SELECTED_MARKER, bordered, choices, confirm_panel, key_hints, visible_width,
};
use crate::ui::terminal::{KeyCode, KeyEvent, Modifiers};
use crate::ui::text::{display_width, truncate_cells, wrap_cells};
use crate::ui::theme::Palette;
use crate::ui::theme::ansi::{Paint, fg, paint};

#[derive(Debug, Clone, PartialEq)]
pub enum WriteTarget {
    Create,
    Area {
        revision: String,
    },
    Entry {
        id: String,
        source: Option<String>,
        revision: String,
    },
    Run {
        id: String,
        source: Option<String>,
    },
}

impl WriteTarget {
    pub fn same_target(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Create, Self::Create) | (Self::Area { .. }, Self::Area { .. }) => true,
            (
                Self::Entry { id, source, .. },
                Self::Entry {
                    id: other,
                    source: other_source,
                    ..
                },
            ) => id == other && source == other_source,
            (
                Self::Run { id, source },
                Self::Run {
                    id: other,
                    source: other_source,
                },
            ) => id == other && source == other_source,
            _ => false,
        }
    }

    pub fn is_written_by(&self, action: &crate::model::session::ManagementAction) -> bool {
        use crate::model::session::ManagementAction;
        match (self, action) {
            (Self::Create, ManagementAction::Add { .. }) => true,
            (Self::Area { .. }, ManagementAction::Save { id: None, .. }) => true,
            (
                Self::Entry { id, source, .. },
                ManagementAction::Save {
                    id: Some(written),
                    source: written_source,
                    ..
                },
            ) => id == written && source == written_source,
            (
                Self::Run { id, source },
                ManagementAction::Run {
                    id: written,
                    source: written_source,
                    ..
                },
            ) => id == written && source == written_source,
            _ => false,
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Effect {
    None,
    Close,
    UseSkill(String),
    Fork,
    Exit,
    UpgradeNow,
    UpgradeSkip(String),
    Approval {
        request_id: String,
        branch_id: String,
        allow: bool,
        remember: bool,
        grant: Option<crate::model::session::GrantRequest>,
    },
    Answers {
        call: Call,
        answers: Vec<Answer>,
    },
    Cancel {
        call: Call,
    },
    Notice(String),
    Resume(String),
    Refresh,
    RetryApproval {
        request_id: String,
        branch_id: String,
    },
    OpenPermissions,
    FocusLine(String),
    Timeline {
        row_id: String,
        action: crate::ui::timeline_panel::TimelineAction,
    },
    InputControl {
        input_id: String,
        action: &'static str,
    },
    Export(crate::commands::export::Format),
    DeleteSession {
        session_id: String,
        name: String,
    },
    EndLine {
        session_id: String,
        projection_id: u64,
        branch_id: String,
    },
    SetDefaultLine {
        session_id: String,
        projection_id: u64,
        branch_id: String,
    },
    StopTask {
        session_id: String,
        projection_id: u64,
        target: crate::model::view::TaskTarget,
    },
    StopMember {
        session_id: String,
        projection_id: u64,
        member_id: String,
    },
    StopTasks {
        session_id: String,
        projection_id: u64,
    },
    WorkflowControl {
        session_id: String,
        projection_id: u64,
        run_id: String,
        action: crate::model::view::WorkflowAction,
    },
    SetPermission(dim_agent_types::PermissionPreset),
    ThemePreview(String),
    ThemeApply(String),
    ThemeRestore(String),
    LanguagePreview(Option<crate::ui::i18n::Locale>),
    LanguageApply(Option<crate::ui::i18n::Locale>),
    LanguageRestore(Option<crate::ui::i18n::Locale>),
    EnvRefresh,
    EnvSetDefault(String),
    EnvAttach(String),
    EnvConnectE2b,
    EnvDetach(String),
    Setting(crate::ui::settings_panel::Setting),
    OpenArea {
        area: crate::model::session::Area,
        note: Option<String>,
    },
    Plugin(crate::model::session::PluginAction),
    Runtime(crate::model::session::RuntimeAction),
    OpenRuntime(String),
    Management(crate::model::session::ManagementRequest),
    EditManagement {
        area: crate::model::session::Area,
        target: WriteTarget,
        text: String,
        seed: Option<serde_json::Value>,
    },
    EditPrompt(PromptField),
    SaveCompaction(String),
    ResetCompaction,
    ResetPrompt(PromptField),
    Provider(crate::model::session::ProviderAction),
    OauthStart(crate::model::session::OauthStart),
    OauthCancel,
    OauthBack,
    OauthPaste(String),
    RefreshAccountModels {
        provider_id: String,
        attempt: u64,
    },
    Connected(String),
    OpenModels,
    Logout(crate::model::session::AccountTarget),
    RemoteAccessLogin,
    LoginStatus(String),
    ChatGptProfiles,
    SelectChatGptProfile {
        profile_id: String,
        attempt: u64,
    },
    LoginUsage(String),
    OpenUrl(String),
    QueryModels {
        query: String,
        after: Option<dim_agent_types::ModelId>,
    },
    ClearModelPreferences {
        query: String,
        batches: usize,
        provider_id: String,
        model_id: String,
        expected_version: u32,
    },
    SelectModel {
        provider_id: String,
        model_id: String,
        reasoning_effort: Option<String>,
        label: String,
    },
    SetEffort {
        model: String,
        value: String,
    },
    ReadModelPolicy,
    SaveIsolation {
        expected_revision: String,
        sandbox: bool,
        network: bool,
    },
    ReadAutoReview,
    SaveAutoReview {
        expected_revision: String,
        model: Option<dim_agent_types::ModelId>,
        decision_model: Option<dim_agent_types::ModelId>,
    },
    SetModelPolicy {
        expected_revision: String,
        policy: crate::model::session::SubagentModelPolicy,
    },
}

fn plain(key: KeyEvent) -> bool {
    key.mods.0 & !Modifiers::SHIFT.0 == 0
}

const REPLACEMENT_TEXT_CELLS: usize = 48;

fn replacements(tool: &str, input: &Value) -> Option<String> {
    if tool != "edit" {
        return None;
    }
    let path = input.get("path")?.as_str()?;
    let count = match input.get("edits") {
        Some(Value::Array(edits)) => edits.len(),
        Some(_) => return None,
        None if input.get("oldText").is_some() => 1,
        None => return None,
    };
    Some(tf(
        if count == 1 {
            "edit {count} replacement in {path}"
        } else {
            "edit {count} replacements in {path}"
        },
        &[("count", &count.to_string()), ("path", path)],
    ))
}

fn replacement_details(tool: &str, input: &Value) -> Vec<String> {
    if tool != "edit" {
        return Vec::new();
    }
    let entries: Vec<&Value> = match input.get("edits") {
        Some(Value::Array(edits)) => edits.iter().collect(),
        Some(_) => return Vec::new(),
        None if input.get("oldText").is_some() => vec![input],
        None => return Vec::new(),
    };
    entries
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let text = |key: &str| {
                truncate_cells(
                    &crate::sanitize::safe_line(
                        entry.get(key).and_then(Value::as_str).unwrap_or(""),
                    ),
                    REPLACEMENT_TEXT_CELLS,
                )
            };
            let every = if entry.get("replaceAll") == Some(&Value::Bool(true)) {
                " · replaceAll"
            } else {
                ""
            };
            format!(
                "  {} · {} → {}{every}",
                index + 1,
                text("oldText"),
                text("newText")
            )
        })
        .collect()
}

fn collapse(text: &str) -> String {
    let mut out = String::new();
    let mut last_space = false;
    for c in text.chars() {
        let c = if matches!(c, '\r' | '\n' | '\t') {
            ' '
        } else {
            c
        };
        if c == ' ' {
            if last_space {
                continue;
            }
            last_space = true;
        } else {
            last_space = false;
        }
        out.push(c);
    }
    out.trim().to_owned()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitReason {
    AgentRunning,
    AskUserPending,
    PermissionPending,
}

impl ExitReason {
    fn text(self) -> &'static str {
        match self {
            Self::AgentRunning => t("The agent is still running."),
            Self::AskUserPending => t("AskUser is waiting for an answer."),
            Self::PermissionPending => t("A permission request is waiting."),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitChoice {
    Exit,
    Stay,
}

impl ExitChoice {
    fn toggle(self) -> Self {
        match self {
            Self::Exit => Self::Stay,
            Self::Stay => Self::Exit,
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Exit => 0,
            Self::Stay => 1,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExitConfirm {
    pub reason: ExitReason,
    focused: ExitChoice,
}

impl ExitConfirm {
    pub fn new(reason: ExitReason) -> Self {
        Self {
            reason,
            focused: ExitChoice::Stay,
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Effect {
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') if plain(key) => Effect::Exit,
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc if plain(key) => Effect::Close,
            KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab => {
                self.focused = self.focused.toggle();
                Effect::None
            }
            KeyCode::Enter => match self.focused {
                ExitChoice::Exit => Effect::Exit,
                ExitChoice::Stay => Effect::Close,
            },
            _ => Effect::None,
        }
    }

    pub fn render(&self, width: usize, p: &Palette) -> Vec<String> {
        let (title, leave, hint) = (
            t("Exit dimcode?"),
            t("Exit"),
            t("y exit · n stay · ←→ move · enter confirm"),
        );
        confirm_panel(
            title,
            &[self.reason.text().to_owned()],
            &[leave.to_owned(), t("Stay").to_owned()],
            self.focused.index(),
            hint,
            width,
            p,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionAction {
    AllowOnce,
    Retry,
    AllowAlways,
    AllowSession,
    AllowWorkspace,
    Reject,
    Permissions,
}

impl PermissionAction {
    fn label(self) -> &'static str {
        match self {
            Self::AllowOnce => t("Allow once"),
            Self::Retry => t("Retry"),
            Self::AllowAlways => t("Allow always"),
            Self::AllowSession => t("Allow for this session"),
            Self::AllowWorkspace => t("Allow for workspace"),
            Self::Reject => t("Reject"),
            Self::Permissions => "Permissions",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PermissionPrompt {
    member: Option<
        Result<
            dim_agent_types::MemberApprovalDescriptorView,
            crate::model::member_approval::DetailError,
        >,
    >,
    offset: Cell<usize>,
    pub request_id: String,
    pub branch_id: String,
    pub reason: String,
    pub tool_name: String,
    pub input: Value,
    pub env: Option<String>,
    pub grant: Option<dim_agent_types::grant::SessionGrant>,
    environments_supported: bool,
    pub selected: usize,
    actions: Vec<PermissionAction>,
}

impl PermissionPrompt {
    pub fn new(
        request_id: String,
        branch_id: String,
        reason: String,
        tool_name: String,
        input: Value,
        always: bool,
    ) -> Self {
        let is_resource =
            tool_name == dim_agent_capabilities::workspace_tools::REQUEST_RESOURCE_ACCESS_TOOL;
        let actions = if is_resource {
            vec![
                PermissionAction::AllowSession,
                PermissionAction::AllowWorkspace,
                PermissionAction::Reject,
            ]
        } else {
            let mut actions = vec![PermissionAction::AllowOnce];
            if always {
                actions.push(PermissionAction::AllowAlways);
            }
            if Self::grant_for(
                &tool_name,
                &input,
                crate::model::session::GrantScope::Session,
            )
            .is_some()
            {
                actions.push(PermissionAction::AllowSession);
            }
            actions.push(PermissionAction::Reject);
            actions.push(PermissionAction::Permissions);
            actions
        };
        Self {
            member: None,
            offset: Cell::new(0),
            request_id,
            branch_id,
            reason,
            tool_name,
            input,
            env: None,
            grant: None,
            environments_supported: false,
            selected: 0,
            actions,
        }
    }

    pub fn with_env(mut self, env: Option<String>, environments_supported: bool) -> Self {
        self.env = env;
        self.environments_supported = environments_supported;
        self.sync_session_grant_action();
        self
    }

    pub fn with_grant(mut self, grant: Option<dim_agent_types::grant::SessionGrant>) -> Self {
        self.grant = grant;
        self
    }

    pub fn set_environments_supported(&mut self, environments_supported: bool) {
        if self.environments_supported != environments_supported {
            self.environments_supported = environments_supported;
            self.sync_session_grant_action();
        }
    }

    fn is_resource_request(&self) -> bool {
        self.tool_name == dim_agent_capabilities::workspace_tools::REQUEST_RESOURCE_ACCESS_TOOL
    }

    fn sync_session_grant_action(&mut self) {
        if self.tool_name == dim_agent_types::MEMBER_APPROVAL_ALLOW || self.is_resource_request() {
            return;
        }
        let allowed = self
            .grant(crate::model::session::GrantScope::Session)
            .is_some();
        let has_action = self.actions.contains(&PermissionAction::AllowSession);
        if allowed && !has_action {
            let index = self
                .actions
                .iter()
                .position(|action| *action == PermissionAction::Reject)
                .unwrap_or(self.actions.len());
            self.actions.insert(index, PermissionAction::AllowSession);
        } else if !allowed && has_action {
            self.actions
                .retain(|action| *action != PermissionAction::AllowSession);
            self.selected = self.selected.min(self.actions.len().saturating_sub(1));
        }
    }

    pub fn set_member(
        &mut self,
        member: Option<
            Result<
                dim_agent_types::MemberApprovalDescriptorView,
                crate::model::member_approval::DetailError,
            >,
        >,
    ) {
        if self.tool_name != dim_agent_types::MEMBER_APPROVAL_ALLOW {
            return;
        }
        self.member = member;
        self.actions = match &self.member {
            Some(Ok(_)) => vec![PermissionAction::AllowOnce, PermissionAction::Reject],
            Some(Err(error)) if error.retryable() => {
                vec![PermissionAction::Retry, PermissionAction::Reject]
            }
            Some(Err(_)) => vec![PermissionAction::Reject],
            None => vec![PermissionAction::Reject],
        };
        self.selected = self.selected.min(self.actions.len() - 1);
    }

    pub fn render_sized(&self, width: usize, height: usize, p: &Palette) -> Vec<String> {
        if self.tool_name == dim_agent_types::MEMBER_APPROVAL_ALLOW {
            return self.member_panel(width, height, p);
        }
        let hint = self.hint(false, p);
        let target = self.target();
        let resolved_line = self.resolved_grant_path().map(|path| {
            tf(
                "Resolves to: {path}",
                &[("path", &crate::sanitize::safe_line(&path))],
            )
        });
        let heading = match &self.env {
            Some(env) => format!("{} [{env}]", t("Permission required")),
            None => t("Permission required").to_owned(),
        };
        if height < 5 {
            return self.compact(
                width,
                height,
                &heading,
                resolved_line
                    .as_deref()
                    .or_else(|| target.last().map(String::as_str)),
                &hint,
                p,
            );
        }
        let inner = width.saturating_sub(4).max(1);
        let title = paint(
            &truncate_cells(&heading, inner),
            Paint {
                fg: Some(&p.warning),
                bold: true,
                ..Paint::default()
            },
        );
        let target_lines: Vec<String> = target
            .into_iter()
            .map(|line| {
                let text = truncate_cells(&line, inner);
                let color = if line.starts_with("# ") {
                    &p.muted
                } else {
                    &p.text
                };
                fg(if text.is_empty() { " " } else { &text }, color)
            })
            .collect();
        let resolved_lines: Vec<String> = resolved_line
            .map(|line| {
                wrap_cells(&line, inner)
                    .into_iter()
                    .map(|row| fg(if row.is_empty() { " " } else { &row }, &p.text))
                    .collect()
            })
            .unwrap_or_default();
        let branch = (self.branch_id != ROOT_BRANCH_ID).then(|| {
            fg(
                &truncate_cells(
                    &tf(
                        "Permission on branch {branch}",
                        &[("branch", &self.branch_id)],
                    ),
                    inner,
                ),
                &p.muted,
            )
        });
        let rows = self.details();
        let labels: Vec<String> = self.actions.iter().map(|a| a.label().to_owned()).collect();
        let decision = choices(&labels, self.selected, p);
        let available = height.saturating_sub(2);
        let max_header = available.saturating_sub(1);
        let target: Vec<String> = if target_lines.len() + resolved_lines.len() <= max_header {
            target_lines.into_iter().chain(resolved_lines).collect()
        } else {
            let kept_resolved: Vec<String> = if resolved_lines.len() <= max_header {
                resolved_lines
            } else {
                let skip = resolved_lines.len() - max_header;
                resolved_lines.into_iter().skip(skip).collect()
            };
            let remaining = max_header.saturating_sub(kept_resolved.len());
            let skip = target_lines.len().saturating_sub(remaining);
            target_lines
                .into_iter()
                .skip(skip)
                .chain(kept_resolved)
                .collect()
        };
        let fixed = target.len() + 1;
        let mut framing = [true, branch.is_some(), true, true];
        for drop in [3, 0, 2, 1] {
            if framing.iter().filter(|keep| **keep).count() + fixed + rows.len().min(3) <= available
            {
                break;
            }
            framing[drop] = false;
        }
        let [top_blank, branch_row, gap_blank, foot_blank] = framing;
        let room = available
            .saturating_sub(fixed + framing.iter().filter(|keep| **keep).count())
            .min(rows.len());
        let mut content = Vec::new();
        if top_blank {
            content.push(String::new());
        }
        if branch_row && let Some(line) = branch {
            content.push(line);
        }
        content.extend(target);
        let scrolls = room > 0 && room < rows.len();
        if scrolls {
            let budget = if room > 1 { room - 1 } else { 1 };
            let offset = window_offset(&self.offset, rows.len(), budget);
            if room > 1 {
                content.push(fg(
                    &truncate_cells(
                        &tf(
                            "replacements {from}-{to} of {count}",
                            &[
                                ("from", &(offset + 1).to_string()),
                                ("to", &(offset + budget).to_string()),
                                ("count", &rows.len().to_string()),
                            ],
                        ),
                        inner,
                    ),
                    &p.muted,
                ));
            }
            content.extend(
                rows[offset..offset + budget]
                    .iter()
                    .map(|line| fg(&truncate_cells(line, inner), &p.text)),
            );
        } else {
            content.extend(
                rows.into_iter()
                    .take(room)
                    .map(|line| fg(&truncate_cells(&line, inner), &p.text)),
            );
        }
        if gap_blank {
            content.push(String::new());
        }
        content.push(decision);
        if foot_blank {
            content.push(String::new());
        }
        bordered(
            &content,
            width,
            None,
            &p.border,
            Some(&title),
            Some(&self.hint(scrolls, p)),
        )
    }

    fn compact(
        &self,
        width: usize,
        height: usize,
        title: &str,
        approved: Option<&str>,
        hint: &str,
        p: &Palette,
    ) -> Vec<String> {
        let labels: Vec<String> = self.actions.iter().map(|a| a.label().to_owned()).collect();
        let decision = choices(&labels, self.selected, p);
        let inner = width.saturating_sub(2).max(1);
        match height {
            0 => Vec::new(),
            1 => vec![truncate_cells(&decision, width)],
            2 => vec![
                paint(
                    &truncate_cells(title, width),
                    Paint {
                        fg: Some(&p.warning),
                        bold: true,
                        ..Paint::default()
                    },
                ),
                truncate_cells(&decision, width),
            ],
            3 => bordered(&[decision], width, None, &p.border, Some(title), Some(hint)),
            _ => bordered(
                &[
                    approved.map_or_else(String::new, |line| {
                        fg(
                            &truncate_cells(&crate::sanitize::safe(line), inner.saturating_sub(2)),
                            &p.text,
                        )
                    }),
                    decision,
                ],
                width,
                None,
                &p.border,
                Some(title),
                Some(hint),
            ),
        }
    }

    fn hint(&self, scrolls: bool, p: &Palette) -> String {
        let keys = if self.is_resource_request() {
            t("y session · n reject · ←→/Tab move · Enter confirm")
        } else if self.always() {
            t("y allow · a always · n reject · ←→/Tab move · Enter confirm")
        } else {
            t("y allow · n reject · ←→/Tab move · Enter confirm")
        };
        let hint = if scrolls {
            format!("{keys} · {}", t("↑↓ scroll"))
        } else {
            keys.to_owned()
        };
        key_hints(&hint, p)
    }

    fn member_panel(&self, width: usize, height: usize, p: &Palette) -> Vec<String> {
        let inner = width.saturating_sub(4).max(1);
        let title = match &self.env {
            Some(env) => format!(
                "{} [{}]",
                t("Subagent tool approval"),
                crate::sanitize::safe(env)
            ),
            None => t("Subagent tool approval").to_owned(),
        };
        let hint = if matches!(&self.member, Some(Ok(_))) {
            "Up/Down scroll · y allow once · n reject"
        } else if self.actions.contains(&PermissionAction::Retry) {
            "Up/Down scroll · r retry · n reject"
        } else {
            "Up/Down scroll · n reject"
        };
        let mut lines = vec![
            format!("Leader branch: {}", self.branch_id),
            format!("Leader reason: {}", self.reason),
        ];
        let approved = match &self.member {
            Some(Ok(detail)) => {
                lines.extend(crate::model::member_approval::lines(
                    detail,
                    self.env.as_deref(),
                ));
                crate::model::member_approval::tool_line(detail)
            }
            Some(Err(error)) => {
                let line = format!("Cannot review member action: {error}");
                lines.push(line.clone());
                line
            }
            None => {
                let line = "Loading member action...".to_owned();
                lines.push(line.clone());
                line
            }
        };
        let wrapped: Vec<_> = lines
            .iter()
            .flat_map(|line| wrap_cells(&crate::sanitize::safe(line), inner))
            .collect();
        if height < 5 {
            return self.compact(width, height, &title, Some(&approved), hint, p);
        }
        let budget = height.saturating_sub(5).max(1);
        let offset = window_offset(&self.offset, wrapped.len(), budget);
        let mut content: Vec<_> = wrapped
            .iter()
            .skip(offset)
            .take(budget)
            .map(|line| fg(line, &p.text))
            .collect();
        content.push(String::new());
        let labels: Vec<_> = self
            .actions
            .iter()
            .map(|action| action.label().to_owned())
            .collect();
        content.push(choices(&labels, self.selected, p));
        bordered(&content, width, None, &p.border, Some(&title), Some(hint))
    }

    fn grant_for(
        tool: &str,
        input: &Value,
        scope: crate::model::session::GrantScope,
    ) -> Option<crate::model::session::GrantRequest> {
        if tool == dim_agent_capabilities::workspace_tools::REQUEST_RESOURCE_ACCESS_TOOL {
            let path = input.get("path")?.as_str()?.to_owned();
            let kind = input.get("kind")?.as_str()?.to_owned();
            let mode = input.get("mode")?.as_str()?.to_owned();
            return Some(crate::model::session::GrantRequest {
                path,
                kind,
                mode,
                scope,
            });
        }
        if !matches!(tool, "read" | "write" | "edit") {
            return None;
        }
        let path = input.get("path")?.as_str()?.to_owned();
        Some(crate::model::session::GrantRequest {
            path,
            kind: "file".into(),
            mode: if tool == "read" { "read" } else { "write" }.into(),
            scope,
        })
    }

    fn grant(
        &self,
        scope: crate::model::session::GrantScope,
    ) -> Option<crate::model::session::GrantRequest> {
        if !self.is_resource_request()
            && !crate::is_verified_local_approval(self.env.as_deref(), self.environments_supported)
        {
            return None;
        }
        Self::grant_for(&self.tool_name, &self.input, scope)
    }

    fn always(&self) -> bool {
        self.actions.contains(&PermissionAction::AllowAlways)
    }

    fn command_preview(&self) -> String {
        if self.is_resource_request()
            && let (Some(mode), Some(kind), Some(path)) = (
                self.input.get("mode").and_then(Value::as_str),
                self.input.get("kind").and_then(Value::as_str),
                self.input.get("path").and_then(Value::as_str),
            )
        {
            return format!("{mode} {kind} {path}");
        }
        let field = |key: &str| self.input.get(key);
        match field("command").or_else(|| field("cmd")) {
            Some(Value::String(text)) => return collapse(text),
            Some(Value::Array(parts)) => {
                return parts
                    .iter()
                    .map(|p| match p {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
            }
            _ => {}
        }
        if let Some(preview) = replacements(&self.tool_name, &self.input) {
            return preview;
        }
        if self.input.is_null() {
            return self.tool_name.clone();
        }
        format!("{} {}", self.tool_name, self.input)
    }

    fn target(&self) -> Vec<String> {
        let title = self
            .input
            .get("title")
            .and_then(Value::as_str)
            .map(collapse)
            .filter(|title| !title.trim().is_empty())
            .map(|title| crate::sanitize::safe(&title).trim().to_owned());
        let mut lines = Vec::new();
        match &title {
            Some(title) => {
                lines.push(format!("# {title}"));
                let reason = self.reason.trim();
                if !reason.is_empty() && reason != title.as_str() {
                    lines.push(format!(
                        "# {}",
                        crate::sanitize::safe(&collapse(reason)).trim()
                    ));
                }
            }
            None if self.reason.trim().is_empty() => {
                lines.push(format!(
                    "# {}",
                    tf("Run {tool}", &[("tool", &self.tool_name)])
                ));
            }
            None => lines.push(format!("# {}", collapse(&self.reason))),
        }
        lines.push(format!("$ {}", self.command_preview()));
        lines
    }

    fn resolved_grant_path(&self) -> Option<String> {
        let input_path = self
            .input
            .get("path")
            .or_else(|| self.input.get("filePath"))
            .and_then(Value::as_str);
        crate::model::view::resolved_grant_path(input_path, self.grant.as_ref())
    }

    fn details(&self) -> Vec<String> {
        replacement_details(&self.tool_name, &self.input)
    }

    fn decide(
        &self,
        allow: bool,
        remember: bool,
        grant: Option<crate::model::session::GrantRequest>,
    ) -> Effect {
        if allow
            && self.tool_name == dim_agent_types::MEMBER_APPROVAL_ALLOW
            && !matches!(self.member, Some(Ok(_)))
        {
            return Effect::None;
        }
        Effect::Approval {
            request_id: self.request_id.clone(),
            branch_id: self.branch_id.clone(),
            allow,
            remember,
            grant,
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Effect {
        match key.code {
            KeyCode::Down => {
                self.offset.set(self.offset.get().saturating_add(1));
                return Effect::None;
            }
            KeyCode::Up => {
                self.offset.set(self.offset.get().saturating_sub(1));
                return Effect::None;
            }
            KeyCode::PageDown => {
                self.offset.set(self.offset.get().saturating_add(8));
                return Effect::None;
            }
            KeyCode::PageUp => {
                self.offset.set(self.offset.get().saturating_sub(8));
                return Effect::None;
            }
            KeyCode::Char('r')
                if self.tool_name == dim_agent_types::MEMBER_APPROVAL_ALLOW
                    && self.actions.contains(&PermissionAction::Retry) =>
            {
                return Effect::RetryApproval {
                    request_id: self.request_id.clone(),
                    branch_id: self.branch_id.clone(),
                };
            }
            _ => {}
        }
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') if plain(key) => {
                if self.is_resource_request() {
                    self.decide(
                        true,
                        false,
                        self.grant(crate::model::session::GrantScope::Session),
                    )
                } else {
                    self.decide(true, false, None)
                }
            }
            KeyCode::Char('n') | KeyCode::Char('N') if plain(key) => {
                self.decide(false, false, None)
            }
            KeyCode::Char('a') | KeyCode::Char('A') if plain(key) && self.always() => {
                self.decide(true, true, None)
            }
            KeyCode::Right | KeyCode::Tab => {
                self.selected = (self.selected + 1) % self.actions.len();
                Effect::None
            }
            KeyCode::Left | KeyCode::BackTab => {
                self.selected = (self.selected + self.actions.len() - 1) % self.actions.len();
                Effect::None
            }
            KeyCode::Enter => match self.actions[self.selected] {
                PermissionAction::AllowOnce => self.decide(true, false, None),
                PermissionAction::Retry => Effect::RetryApproval {
                    request_id: self.request_id.clone(),
                    branch_id: self.branch_id.clone(),
                },
                PermissionAction::AllowAlways => self.decide(true, true, None),
                PermissionAction::AllowSession => self.decide(
                    true,
                    false,
                    self.grant(crate::model::session::GrantScope::Session),
                ),
                PermissionAction::AllowWorkspace => self.decide(
                    true,
                    false,
                    self.grant(crate::model::session::GrantScope::Workspace),
                ),
                PermissionAction::Reject => self.decide(false, false, None),
                PermissionAction::Permissions => Effect::OpenPermissions,
            },
            _ => Effect::None,
        }
    }
}

pub struct EffortPrompt {
    result: Option<Result<crate::client::configure::EffortChoices, String>>,
    selected: usize,
}

impl EffortPrompt {
    pub fn new() -> Self {
        Self {
            result: None,
            selected: 0,
        }
    }

    pub fn set_choices(&mut self, result: Result<crate::client::configure::EffortChoices, String>) {
        self.selected = result
            .as_ref()
            .ok()
            .and_then(|choices| {
                choices
                    .choices
                    .iter()
                    .position(|value| Some(value) == choices.current.as_ref())
            })
            .unwrap_or(0);
        self.result = Some(result);
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Effect {
        if key.code == KeyCode::Esc {
            return Effect::Close;
        }
        let Some(Ok(choices)) = &self.result else {
            return Effect::None;
        };
        if !plain(key) || choices.choices.is_empty() {
            return Effect::None;
        }
        match key.code {
            KeyCode::Up => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down => {
                self.selected = (self.selected + 1).min(choices.choices.len() - 1);
            }
            KeyCode::Char(digit @ '1'..='9') => {
                let index = digit as usize - '1' as usize;
                if index < choices.choices.len() {
                    self.selected = index;
                }
            }
            KeyCode::Enter => {
                return Effect::SetEffort {
                    model: choices.model.clone(),
                    value: choices.choices[self.selected].clone(),
                };
            }
            _ => {}
        }
        Effect::None
    }

    pub fn render(&self, width: usize, rows: usize, p: &Palette) -> Vec<String> {
        let inner = width.saturating_sub(4).max(1);
        let mut body = Body {
            head: Vec::new(),
            rows: Vec::new(),
        };
        let available = matches!(&self.result, Some(Ok(choices)) if !choices.choices.is_empty());
        let hint = if available {
            t("↑↓ move · 1-9 select · Enter apply · Esc cancel")
        } else {
            t("Esc cancel")
        };
        let mut hints: Vec<String> = Vec::new();
        for part in hint.split(" · ") {
            if let Some(line) = hints.last_mut()
                && display_width(line) + 3 + display_width(part) <= inner
            {
                line.push_str(" · ");
                line.push_str(part);
            } else {
                hints.push(truncate_cells(part, inner));
            }
        }
        let body_rows = rows.saturating_sub(2 + hints.len()).max(1);
        match &self.result {
            None => body
                .head
                .push(Line::text(t("Loading reasoning efforts…").to_owned())),
            Some(Err(error)) => {
                body.head
                    .extend(wrap_cells(error, inner).into_iter().map(Line::warn));
            }
            Some(Ok(choices)) => {
                body.head.push(Line::text(choices.model.clone()));
                body.head.push(Line::text(tf(
                    "Current: {value}",
                    &[(
                        "value",
                        choices.current.as_deref().unwrap_or(t("Model default")),
                    )],
                )));
                if choices.choices.is_empty() {
                    body.head.extend(
                        wrap_cells(t("This model does not advertise reasoning efforts."), inner)
                            .into_iter()
                            .map(Line::text),
                    );
                } else {
                    body.head.push(Line::text(String::new()));
                    body.head.truncate(body_rows.saturating_sub(1));
                    for (index, value) in choices.choices.iter().enumerate() {
                        let focused = self.selected == index;
                        let prefix = row_prefix(
                            focused,
                            index,
                            choices.choices.len().to_string().len(),
                            mark(false, choices.current.as_ref() == Some(value)),
                        );
                        body.rows.push(Row {
                            lines: vec![Line::choice(format!("{prefix}{value}"), focused)],
                            selected: focused,
                        });
                    }
                }
            }
        }
        let mut content: Vec<String> = fit_body(&body, body_rows)
            .iter()
            .map(|line| line_text(line, inner, p))
            .collect();
        content.extend(hints.iter().map(|line| key_hints(line, p)));
        bordered(
            &content,
            width,
            None,
            &p.border,
            Some(t("Reasoning effort")),
            None,
        )
    }
}

pub struct AskUserPrompt {
    pub call: Call,
    pub sending: bool,
    pub error: Option<String>,
    pub active_tab: usize,
    pub option_index: usize,
    pub selections: BTreeMap<String, Vec<String>>,
    pub custom_answers: BTreeMap<String, String>,
    pub typing: bool,
    pub draft: LineInput,
    pub missing_tab: Option<usize>,
}

impl AskUserPrompt {
    pub fn new(call: Call) -> Self {
        Self {
            call,
            sending: false,
            error: None,
            active_tab: 0,
            option_index: 0,
            selections: BTreeMap::new(),
            custom_answers: BTreeMap::new(),
            typing: false,
            draft: LineInput::new(""),
            missing_tab: None,
        }
    }

    fn on_confirm_tab(&self) -> bool {
        self.active_tab >= self.call.questions.len()
    }

    fn question(&self) -> Option<&Question> {
        self.call.questions.get(self.active_tab)
    }

    fn move_tab(&mut self, direction: isize) {
        if self.call.questions.is_empty() {
            return;
        }
        let next = (self.active_tab as isize + direction)
            .clamp(0, self.call.questions.len() as isize) as usize;
        self.set_tab(next);
    }

    fn set_tab(&mut self, next: usize) {
        if self.call.questions.is_empty() || next == self.active_tab {
            return;
        }
        let next = next.min(self.call.questions.len());
        self.active_tab = next;
        self.option_index = 0;
        self.typing = false;
        self.draft = LineInput::new(
            &self
                .call
                .questions
                .get(next)
                .and_then(|q| self.custom_answers.get(&q.id).cloned())
                .unwrap_or_default(),
        );
    }

    fn move_option(&mut self, direction: isize) {
        let Some(question) = self.question() else {
            return;
        };
        let rows = question.options.len() + usize::from(question.allow_custom);
        let next = (self.option_index as isize + direction).clamp(0, rows as isize - 1) as usize;
        if next != self.option_index {
            self.option_index = next;
            self.typing = false;
        }
    }

    fn toggle(&mut self, label: &str) {
        let Some(question) = self.question() else {
            return;
        };
        let id = question.id.clone();
        let current = self.selections.entry(id).or_default();
        if let Some(at) = current.iter().position(|v| v == label) {
            current.remove(at);
        } else {
            current.push(label.to_owned());
        }
        self.missing_tab = None;
    }

    fn select_single(&mut self, label: &str) {
        let Some(question) = self.question() else {
            return;
        };
        let id = question.id.clone();
        self.selections.insert(id.clone(), vec![label.to_owned()]);
        self.custom_answers.remove(&id);
        self.missing_tab = None;
    }

    fn activate_preset(&mut self) {
        let Some(question) = self.question() else {
            return;
        };
        let Some(option) = question.options.get(self.option_index) else {
            return;
        };
        let label = option.label.clone();
        if question.multi_select {
            self.toggle(&label);
        } else {
            self.select_single(&label);
            self.move_tab(1);
        }
    }

    fn enter_typing(&mut self) {
        let Some(question) = self.question() else {
            return;
        };
        if !question.allow_custom || self.option_index != question.options.len() {
            return;
        }
        let draft = self
            .custom_answers
            .get(&question.id)
            .cloned()
            .unwrap_or_default();
        self.typing = true;
        self.draft = LineInput::new(&draft);
    }

    fn sync_draft(&mut self) {
        let Some(question) = self.question() else {
            return;
        };
        let id = question.id.clone();
        let multi = question.multi_select;
        let text = self.draft.text().trim().to_owned();
        if text.is_empty() {
            self.custom_answers.remove(&id);
            return;
        }
        self.custom_answers.insert(id.clone(), text);
        self.missing_tab = None;
        if !multi {
            self.selections.remove(&id);
        }
    }

    fn stop_typing(&mut self, advance: bool) {
        self.typing = false;
        self.draft.clear();
        if advance
            && let Some(question) = self.question()
            && self.custom_answers.contains_key(&question.id)
        {
            self.move_tab(1);
        }
    }

    fn collect(&self) -> Result<Vec<Answer>, usize> {
        let mut answers = Vec::new();
        for (index, question) in self.call.questions.iter().enumerate() {
            let selected = self
                .selections
                .get(&question.id)
                .cloned()
                .unwrap_or_default();
            let custom = self
                .custom_answers
                .get(&question.id)
                .filter(|text| !text.trim().is_empty())
                .cloned();
            if selected.is_empty() && custom.is_none() {
                return Err(index);
            }
            answers.push(Answer {
                question_id: question.id.clone(),
                selected,
                custom,
            });
        }
        Ok(answers)
    }

    fn answer_text(&self, question: &Question) -> Option<String> {
        let custom = self
            .custom_answers
            .get(&question.id)
            .map(|c| c.trim().to_owned())
            .unwrap_or_default();
        let mut parts: Vec<String> = self
            .selections
            .get(&question.id)
            .cloned()
            .unwrap_or_default();
        if !custom.is_empty() {
            parts.push(custom);
        }
        (!parts.is_empty()).then(|| parts.join(", "))
    }

    fn cancel(&self) -> Effect {
        Effect::Cancel {
            call: self.call.clone(),
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Effect {
        if self.sending {
            return Effect::None;
        }
        if self.typing {
            return self.handle_typing_key(key);
        }
        if let KeyCode::Char(c) = key.code
            && plain(key)
            && c != ' '
            && self
                .question()
                .is_some_and(|q| q.allow_custom && self.option_index == q.options.len())
        {
            self.enter_typing();
            return self.handle_typing_key(key);
        }
        match key.code {
            KeyCode::Esc => return self.cancel(),
            KeyCode::Tab => {
                self.move_tab(if key.mods.contains(Modifiers::SHIFT) {
                    -1
                } else {
                    1
                });
            }
            KeyCode::BackTab | KeyCode::Left => self.move_tab(-1),
            KeyCode::Right => self.move_tab(1),
            KeyCode::Up | KeyCode::Char('k') => self.move_option(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_option(1),
            KeyCode::Char(' ') => {
                let Some(question) = self.question() else {
                    return Effect::None;
                };
                if self.option_index >= question.options.len() {
                    self.enter_typing();
                } else {
                    let label = question.options[self.option_index].label.clone();
                    if question.multi_select {
                        self.toggle(&label);
                    } else {
                        self.select_single(&label);
                    }
                }
            }
            KeyCode::Enter => {
                if self.on_confirm_tab() {
                    return match self.collect() {
                        Ok(answers) => Effect::Answers {
                            call: self.call.clone(),
                            answers,
                        },
                        Err(missing) => {
                            self.active_tab = missing;
                            self.option_index = 0;
                            self.missing_tab = Some(missing);
                            self.typing = false;
                            self.draft.clear();
                            Effect::None
                        }
                    };
                }
                let Some(question) = self.question() else {
                    return Effect::None;
                };
                if self.option_index >= question.options.len() {
                    self.enter_typing();
                } else if question.multi_select {
                    self.move_tab(1);
                } else {
                    self.activate_preset();
                }
            }
            KeyCode::Char(c) if c.is_ascii_digit() && c != '0' => {
                let digit = c as usize - '0' as usize;
                if self.on_confirm_tab() {
                    if digit <= self.call.questions.len() {
                        self.set_tab(digit - 1);
                    }
                } else if let Some(question) = self.question()
                    && digit <= question.options.len() + usize::from(question.allow_custom)
                {
                    let custom = digit > question.options.len();
                    self.option_index = digit - 1;
                    if custom {
                        self.enter_typing();
                    } else {
                        self.activate_preset();
                    }
                }
            }
            _ => {}
        }
        Effect::None
    }

    fn handle_typing_key(&mut self, key: KeyEvent) -> Effect {
        match key.code {
            KeyCode::Esc => self.stop_typing(false),
            KeyCode::Enter => self.stop_typing(true),
            _ => {
                self.draft.handle_key(key);
                self.sync_draft();
            }
        }
        Effect::None
    }

    pub fn paste(&mut self, text: &str) {
        if self.sending {
            return;
        }
        if !self.typing {
            self.enter_typing();
        }
        if self.typing {
            self.draft.paste(text);
            self.sync_draft();
        }
    }

    pub fn cursor(&self, width: usize, max_rows: usize) -> Option<(usize, usize)> {
        let (inner, lines) = self.layout(width, max_rows);
        let (index, caret) = lines
            .iter()
            .enumerate()
            .find_map(|(index, line)| Some((index, line.caret?)))?;
        let above = 3 + usize::from(self.error.is_some());
        Some((above + index, 2 + caret.min(inner)))
    }

    fn tab_row(&self, inner: usize, p: &Palette) -> String {
        let mut labels: Vec<String> = self
            .call
            .questions
            .iter()
            .map(|q| {
                let tick = if self.answer_text(q).is_some() {
                    "✓"
                } else {
                    " "
                };
                format!(
                    "{tick} {}",
                    crate::sanitize::safe(q.header.as_deref().unwrap_or(t("Question")))
                )
            })
            .collect();
        labels.push(t("Confirm").to_owned());
        let tabs = choices(&labels, self.active_tab, p);
        let counter = format!("{}/{}", self.active_tab + 1, labels.len());
        if visible_width(&tabs) > inner {
            let label = truncate_cells(
                &format!("{SELECTED_MARKER}{}", labels[self.active_tab]),
                inner.saturating_sub(counter.len() + 1),
            );
            return fg(
                &truncate_cells(&format!("{label} {counter}"), inner),
                &p.accent,
            );
        }
        let used = visible_width(&tabs) + counter.len();
        if inner < used + 2 {
            return tabs;
        }
        format!(
            "{tabs}{}{}",
            " ".repeat(inner - used),
            fg(&counter, &p.faint)
        )
    }

    pub fn render(&self, width: usize, max_rows: usize, p: &Palette) -> Vec<String> {
        let (inner, lines) = self.layout(width, max_rows);
        let origin = if self.call.branch_id == ROOT_BRANCH_ID {
            String::new()
        } else {
            line_text(
                &Line::text(tf(
                    "Question on branch {branch}",
                    &[("branch", &self.call.branch_id)],
                )),
                inner,
                p,
            )
        };
        let mut content = vec![self.tab_row(inner, p), origin];
        if let Some(error) = &self.error {
            content.push(line_text(&Line::warn(error), inner, p));
        }
        for line in lines {
            content.push(line_text(&line, inner, p));
        }
        let hint = key_hints(&self.hint(inner), p);
        bordered(&content, width, None, &p.border, None, Some(&hint))
    }

    fn layout(&self, width: usize, max_rows: usize) -> (usize, Vec<Line>) {
        const CHROME: usize = 4;
        let inner = width.saturating_sub(4).max(1);
        let limit = max_rows
            .saturating_sub(CHROME + usize::from(self.error.is_some()))
            .max(1);
        let roomy = self.body(inner, true);
        let body = if body_rows(&roomy) <= limit {
            roomy
        } else {
            self.body(inner, false)
        };
        (inner, fit_body(&body, limit))
    }

    fn hint(&self, width: usize) -> String {
        if self.sending {
            return t("Sending answer…").to_owned();
        }
        if self.typing {
            return t("Enter save · Esc back").to_owned();
        }
        let (full, compact) = if self.on_confirm_tab() {
            (
                "Enter submit · 1-9 edit · Tab/←→ back · / commands · Esc decline",
                "Enter submit · Tab edit · / commands · Esc decline",
            )
        } else if self
            .question()
            .is_some_and(|question| question.multi_select)
        {
            (
                "↑↓ move · Space toggle · Enter next · Tab/←→ switch · / commands · Esc decline",
                "Space toggle · Tab next · / commands · Esc decline",
            )
        } else {
            (
                "↑↓ move · 1-9 select · Enter next · Tab/←→ switch · / commands · Esc decline",
                "1-9 select · Tab next · / commands · Esc decline",
            )
        };
        if visible_width(t(full)) <= width {
            t(full).to_owned()
        } else {
            t(compact).to_owned()
        }
    }

    fn body(&self, width: usize, roomy: bool) -> Body {
        if self.on_confirm_tab() {
            return self.review(roomy);
        }
        let Some(question) = self.question() else {
            return Body {
                head: vec![Line::warn(t(
                    "AskUserQuestion received an invalid payload.",
                ))],
                rows: Vec::new(),
            };
        };
        let mut head: Vec<Line> = wrap_cells(&question.question, width)
            .into_iter()
            .map(Line::text)
            .collect();
        if self.missing_tab == Some(self.active_tab) {
            head.push(Line::warn(tf(
                "Missing answer for Q{index}",
                &[("index", &(self.active_tab + 1).to_string())],
            )));
        }
        if roomy {
            head.push(Line::text(String::new()));
        }
        let selected_values = self
            .selections
            .get(&question.id)
            .cloned()
            .unwrap_or_default();
        let index_width = (question.options.len() + 1).to_string().len();
        let detail_indent = " ".repeat(2 + index_width + 1 + 4);
        let multi = question.multi_select;
        let mut rows: Vec<Row> = Vec::new();
        for (index, option) in question.options.iter().enumerate() {
            let selected = self.option_index == index;
            let prefix = row_prefix(
                selected,
                index,
                index_width,
                mark(multi, selected_values.contains(&option.label)),
            );
            let rendered = match &option.description {
                None => vec![Line::choice(format!("{prefix}{}", option.label), selected)],
                Some(description) if !roomy => vec![Line::choice(
                    format!("{prefix}{} · {description}", option.label),
                    selected,
                )],
                Some(description) => vec![
                    Line::choice(format!("{prefix}{}", option.label), selected),
                    Line::detail(format!("{detail_indent}{description}"), selected),
                ],
            };
            rows.push(Row {
                lines: rendered,
                selected,
            });
        }
        if !question.allow_custom {
            return Body { head, rows };
        }
        let index = question.options.len();
        let selected = self.option_index == index;
        let stored = self
            .custom_answers
            .get(&question.id)
            .cloned()
            .unwrap_or_default();
        let draft = if self.typing {
            self.draft.text().to_owned()
        } else {
            stored.clone()
        };
        let prefix = row_prefix(
            selected,
            index,
            index_width,
            mark(multi, !stored.is_empty()),
        );
        let label = format!("{prefix}{}", t("Type your own answer"));
        let lines = if !self.typing && draft.is_empty() {
            vec![Line::choice(label, selected)]
        } else {
            let field = |lead: &str, line: fn(String, bool) -> Line| {
                let lead_width = display_width(lead);
                if !self.typing {
                    return line(format!("{lead}{draft}"), selected);
                }
                let (window, column) = self.draft.view(width.saturating_sub(lead_width).max(1));
                let mut line = line(format!("{lead}{window}"), selected);
                line.caret = Some(lead_width + column);
                line
            };
            if roomy {
                vec![
                    Line::choice(label, selected),
                    field(&detail_indent, Line::detail),
                ]
            } else {
                vec![field(&format!("{label}: "), Line::choice)]
            }
        };
        rows.push(Row { lines, selected });
        Body { head, rows }
    }

    fn review(&self, roomy: bool) -> Body {
        let mut head = vec![Line {
            text: t("Review your answers and press Enter to submit.").to_owned(),
            tone: Tone::Detail,
            caret: None,
        }];
        if roomy {
            head.push(Line::text(String::new()));
        }
        let index_width = self.call.questions.len().to_string().len();
        let rows = self
            .call
            .questions
            .iter()
            .enumerate()
            .map(|(index, question)| {
                let answer = self.answer_text(question);
                let label = format!(
                    "{}{:>index_width$} {}",
                    " ".repeat(2),
                    index + 1,
                    question.header.as_deref().unwrap_or(t("Question"))
                );
                let shown = answer
                    .clone()
                    .unwrap_or_else(|| t("Not answered").to_owned());
                let lines = if roomy {
                    vec![
                        Line::text(label),
                        Line {
                            text: format!("{}{shown}", " ".repeat(2 + index_width + 1)),
                            tone: if answer.is_some() {
                                Tone::FocusedDetail
                            } else {
                                Tone::Warning
                            },
                            caret: None,
                        },
                    ]
                } else {
                    vec![Line {
                        text: format!("{label}: {shown}"),
                        tone: if answer.is_some() {
                            Tone::Text
                        } else {
                            Tone::Warning
                        },
                        caret: None,
                    }]
                };
                Row {
                    lines,
                    selected: false,
                }
            })
            .collect();
        Body { head, rows }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tone {
    Text,
    Detail,
    FocusedDetail,
    Warning,
    Selected,
}

#[derive(Debug, Clone)]
struct Line {
    text: String,
    tone: Tone,
    caret: Option<usize>,
}

impl Line {
    fn text(text: String) -> Self {
        Self {
            text,
            tone: Tone::Text,
            caret: None,
        }
    }
    fn warn(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            tone: Tone::Warning,
            caret: None,
        }
    }
    fn detail(text: String, selected: bool) -> Self {
        Self {
            text,
            tone: if selected {
                Tone::FocusedDetail
            } else {
                Tone::Detail
            },
            caret: None,
        }
    }
    fn choice(text: String, selected: bool) -> Self {
        Self {
            text,
            tone: if selected { Tone::Selected } else { Tone::Text },
            caret: None,
        }
    }
}

struct Row {
    lines: Vec<Line>,
    selected: bool,
}

struct Body {
    head: Vec<Line>,
    rows: Vec<Row>,
}

fn body_rows(body: &Body) -> usize {
    body.head.len() + body.rows.iter().map(|r| r.lines.len()).sum::<usize>()
}

fn row_prefix(selected: bool, index: usize, index_width: usize, mark: &str) -> String {
    format!(
        "{}{:>index_width$} {mark} ",
        if selected {
            SELECTED_MARKER
        } else {
            IDLE_MARKER
        },
        index + 1
    )
}

fn mark(multi: bool, checked: bool) -> &'static str {
    match (multi, checked) {
        (true, true) => "[x]",
        (true, false) => "[ ]",
        (false, true) => "(•)",
        (false, false) => "( )",
    }
}

fn window(rows: &[Row], limit: usize) -> Vec<Line> {
    let anchor = rows.iter().position(|r| r.selected).unwrap_or(0);
    let Some(focused) = rows.get(anchor) else {
        return Vec::new();
    };
    if focused.lines.len() >= limit {
        return focused.lines.iter().take(limit).cloned().collect();
    }
    let (mut start, mut end, mut used, mut prefer_end) =
        (anchor, anchor, focused.lines.len(), true);
    loop {
        let next_end = rows.get(end + 1);
        let next_start = if start > 0 { rows.get(start - 1) } else { None };
        let fits_end = next_end.is_some_and(|r| used + r.lines.len() <= limit);
        let fits_start = next_start.is_some_and(|r| used + r.lines.len() <= limit);
        if fits_end && (prefer_end || !fits_start) {
            end += 1;
            used += rows[end].lines.len();
            prefer_end = false;
        } else if fits_start {
            start -= 1;
            used += rows[start].lines.len();
            prefer_end = true;
        } else {
            break;
        }
    }
    rows[start..=end]
        .iter()
        .flat_map(|r| r.lines.clone())
        .collect()
}

fn window_offset(offset: &Cell<usize>, rows: usize, budget: usize) -> usize {
    let start = offset.get().min(rows.saturating_sub(budget));
    offset.set(start);
    start
}

fn fit_body(body: &Body, limit: usize) -> Vec<Line> {
    if body_rows(body) <= limit {
        let mut out = body.head.clone();
        out.extend(body.rows.iter().flat_map(|r| r.lines.clone()));
        return out;
    }
    if body.head.len() >= limit {
        return body.head.iter().take(limit).cloned().collect();
    }
    let mut out = body.head.clone();
    out.extend(window(&body.rows, limit - body.head.len()));
    out
}

fn line_text(line: &Line, width: usize, p: &Palette) -> String {
    if line.text.is_empty() {
        return String::new();
    }
    let color = match line.tone {
        Tone::Selected => &p.accent,
        Tone::Warning => &p.warning,
        Tone::Detail => &p.faint,
        Tone::FocusedDetail => &p.muted,
        Tone::Text => &p.text,
    };
    paint(
        &truncate_cells(&crate::sanitize::safe(&line.text), width),
        Paint {
            fg: Some(color),
            bold: line.tone == Tone::Selected,
            ..Paint::default()
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::question::Choice;
    use crate::ui::theme::{Appearance, ColorMode, Theme};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, Modifiers::NONE)
    }

    fn strip(s: &str) -> String {
        let mut out = String::new();
        let mut skip = false;
        for c in s.chars() {
            match (skip, c) {
                (false, '\x1b') => skip = true,
                (true, 'm') => skip = false,
                (false, c) => out.push(c),
                _ => {}
            }
        }
        out
    }

    fn dinner(multi_select: bool) -> AskUserPrompt {
        AskUserPrompt::new(Call {
            request_id: "ask-1".into(),
            branch_id: "main".into(),
            call_id: "call-1".into(),
            questions: vec![Question {
                id: "dinner".into(),
                header: Some("Dinner".into()),
                question: "What should we eat tonight?".into(),
                multi_select,
                allow_custom: true,
                options: vec![
                    Choice {
                        label: "Hotpot".into(),
                        description: Some("Takes longer".into()),
                    },
                    Choice {
                        label: "Ramen".into(),
                        description: None,
                    },
                    Choice {
                        label: "Fried rice".into(),
                        description: None,
                    },
                ],
            }],
        })
    }

    #[test]
    fn permission_keys_map_to_decisions() {
        let mut p = PermissionPrompt::new(
            "r1".into(),
            "main".into(),
            "source: tool_rule".into(),
            "exec".into(),
            serde_json::json!({"command": "npm test"}),
            true,
        );
        assert!(matches!(
            p.handle_key(key(KeyCode::Char('y'))),
            Effect::Approval {
                allow: true,
                remember: false,
                ..
            }
        ));
        assert!(matches!(
            p.handle_key(key(KeyCode::Char('n'))),
            Effect::Approval { allow: false, .. }
        ));
        p.handle_key(key(KeyCode::Right));
        match p.handle_key(key(KeyCode::Enter)) {
            Effect::Approval {
                allow, remember, ..
            } => assert!(allow && remember),
            other => panic!("{other:?}"),
        }
        let mut p = PermissionPrompt::new(
            "r2".into(),
            "main".into(),
            String::new(),
            "edit".into(),
            serde_json::json!({"path": "a"}),
            false,
        );
        assert!(matches!(
            p.handle_key(key(KeyCode::Char('a'))),
            Effect::None
        ));
        p.handle_key(key(KeyCode::Right));
        assert!(matches!(
            p.handle_key(key(KeyCode::Enter)),
            Effect::Approval {
                allow: true,
                grant: Some(_),
                ..
            }
        ));
        p.handle_key(key(KeyCode::Right));
        assert!(matches!(
            p.handle_key(key(KeyCode::Enter)),
            Effect::Approval { allow: false, .. }
        ));
        p.handle_key(key(KeyCode::Right));
        assert!(matches!(
            p.handle_key(key(KeyCode::Enter)),
            Effect::OpenPermissions
        ));

        let read = PermissionPrompt::grant_for(
            "read",
            &serde_json::json!({"path": "a"}),
            crate::model::session::GrantScope::Session,
        )
        .unwrap();
        assert_eq!(
            (read.path.as_str(), read.kind.as_str(), read.mode.as_str()),
            ("a", "file", "read")
        );
        let write = PermissionPrompt::grant_for(
            "write",
            &serde_json::json!({"path": "a"}),
            crate::model::session::GrantScope::Session,
        )
        .unwrap();
        assert_eq!(
            (
                write.path.as_str(),
                write.kind.as_str(),
                write.mode.as_str()
            ),
            ("a", "file", "write")
        );
        assert!(
            PermissionPrompt::grant_for(
                "exec",
                &serde_json::json!({"path": "a"}),
                crate::model::session::GrantScope::Session,
            )
            .is_none()
        );
    }

    #[test]
    fn permission_panel_matches_the_reference_layout() {
        let theme = Theme::system(ColorMode::TrueColor, Appearance::Dark, None);
        let p = PermissionPrompt::new(
            "r1".into(),
            "main".into(),
            "source: tool_rule".into(),
            "edit".into(),
            serde_json::json!({"path": "src/index.ts"}),
            false,
        );
        let rows: Vec<String> = p
            .render_sized(100, 40, &theme.palette)
            .iter()
            .map(|r| strip(r))
            .collect();
        assert!(rows[0].starts_with("╭─ Permission required ─"));
        assert!(rows[2].contains("# source: tool_rule"));
        assert!(rows[3].contains("$ edit {\"path\":\"src/index.ts\"}"));
        assert!(rows[5].contains("› Allow once   "));
        assert!(!rows[5].contains("Allow always"));
        assert!(rows[5].contains("Reject   "));
        assert!(rows[5].contains("Permissions"));
        assert!(rows[7].ends_with("─ y allow · n reject · ←→/Tab move · Enter confirm ─╯"));
        assert!(
            !p.render_sized(100, 40, &theme.palette)
                .iter()
                .any(|row| strip(row).contains("Permission on branch"))
        );
        let line = PermissionPrompt::new(
            "r2".into(),
            "b-7c".into(),
            "source: tool_rule".into(),
            "exec".into(),
            serde_json::json!({"command": "cargo test"}),
            true,
        );
        let rows: Vec<String> = line
            .render_sized(100, 40, &theme.palette)
            .iter()
            .map(|row| strip(row))
            .collect();
        assert!(rows[2].contains("Permission on branch b-7c"), "{rows:#?}");
        assert!(rows[3].contains("# source: tool_rule"), "{rows:#?}");
    }

    #[test]
    fn exec_prompt_shows_the_command_without_a_boundary() {
        let theme = Theme::system(ColorMode::TrueColor, Appearance::Dark, None);
        let p = PermissionPrompt::new(
            "r1".into(),
            "main".into(),
            "Tool `exec` requires approval for starting processes under the workspace-write preset"
                .into(),
            "exec".into(),
            serde_json::json!({"command": "curl https://example.com", "sandbox": "host"}),
            true,
        );
        let rows: Vec<String> = p
            .render_sized(100, 40, &theme.palette)
            .iter()
            .map(|r| strip(r))
            .collect();
        assert!(rows[3].contains("$ curl https://example.com"));
        assert!(
            !rows.iter().any(|row| row.contains("boundary")),
            "{rows:#?}"
        );
    }

    #[test]
    fn edit_prompt_previews_the_replacements_by_count() {
        let preview = |input| {
            let p = PermissionPrompt::new(
                "r1".into(),
                "main".into(),
                "source: tool_rule".into(),
                "edit".into(),
                input,
                false,
            );
            let mut lines = p.target();
            lines.extend(p.details());
            lines
        };
        let two = preview(serde_json::json!({"path": "src/lib.rs", "edits": [
            {"oldText": "one", "newText": "first"},
            {"oldText": "two", "newText": "second"},
        ]}));
        assert!(
            two[1].contains("$ edit 2 replacements in src/lib.rs"),
            "{two:#?}"
        );
        assert!(
            !two[1].contains("oldText") && !two[1].contains("first"),
            "the count line carries the count, not the texts: {two:#?}"
        );
        assert!(
            two[2..]
                .iter()
                .any(|line| line.contains("1") && line.contains("one") && line.contains("first")),
            "{two:#?}"
        );
        assert!(
            two[2..]
                .iter()
                .any(|line| line.contains("2") && line.contains("two") && line.contains("second")),
            "{two:#?}"
        );
        let recorded =
            preview(serde_json::json!({"path": "src/lib.rs", "oldText": "a", "newText": "b"}));
        assert!(
            recorded[1].contains("$ edit 1 replacement in src/lib.rs"),
            "{recorded:#?}"
        );
        assert!(
            recorded[2].contains("1 · a → b"),
            "a recorded pair shows its texts: {recorded:#?}"
        );
    }

    #[test]
    fn two_edit_prompts_for_one_file_read_differently() {
        let preview = |input| {
            let p = PermissionPrompt::new(
                "r1".into(),
                "main".into(),
                "source: tool_rule".into(),
                "edit".into(),
                input,
                false,
            );
            let mut lines = p.target();
            lines.extend(p.details());
            lines
        };
        let on = preview(serde_json::json!({"path": "src/lib.rs", "edits": [
            {"oldText": "enabled = false", "newText": "enabled = true", "replaceAll": true},
        ]}));
        let off = preview(serde_json::json!({"path": "src/lib.rs", "edits": [
            {"oldText": "enabled = true", "newText": "enabled = false", "replaceAll": true},
        ]}));
        assert_eq!(
            on[1], off[1],
            "both calls count one replacement in one file"
        );
        assert_ne!(
            on, off,
            "opposite values into one file must not read the same"
        );
        assert!(
            on[2].contains("1 · enabled = false → enabled = true · replaceAll"),
            "{on:#?}"
        );
        assert!(
            off[2].contains("1 · enabled = true → enabled = false · replaceAll"),
            "{off:#?}"
        );
    }

    #[test]
    fn a_long_replacement_is_cut_but_every_entry_still_shows() {
        let p = PermissionPrompt::new(
            "r1".into(),
            "main".into(),
            "source: tool_rule".into(),
            "edit".into(),
            serde_json::json!({"path": "src/lib.rs", "edits": [
                {"oldText": "a", "newText": "x".repeat(400)},
                {"oldText": "b", "newText": "c"},
            ]}),
            false,
        );
        let mut rows = p.target();
        rows.extend(p.details());
        assert_eq!(rows.len(), 4, "{rows:#?}");
        assert!(rows[2].contains('…'), "the long text is cut: {rows:#?}");
        assert!(rows[3].contains("2 · b → c"), "{rows:#?}");
    }

    #[test]
    fn a_sized_approval_keeps_the_target_and_the_choices_at_every_height() {
        let theme = Theme::system(ColorMode::TrueColor, Appearance::Dark, None);
        let edits: Vec<_> = (1..=30)
            .map(|n| serde_json::json!({"oldText": format!("old {n}"), "newText": format!("new {n}")}))
            .collect();
        let p = PermissionPrompt::new(
            "r1".into(),
            "main".into(),
            "source: tool_rule".into(),
            "edit".into(),
            serde_json::json!({"path": "src/lib.rs", "edits": edits}),
            true,
        );
        let rows = |height| -> Vec<String> {
            p.render_sized(80, height, &theme.palette)
                .iter()
                .map(|r| strip(r))
                .collect()
        };
        for height in 0..5 {
            let rows = rows(height);
            assert!(
                rows.len() <= height,
                "{height}: the panel is {} rows, {rows:#?}",
                rows.len()
            );
        }
        assert!(
            rows(0).is_empty(),
            "no row is drawn in none: {:#?}",
            rows(0)
        );
        assert!(
            rows(1).iter().any(|row| row.contains("Allow once")),
            "one row is the choices: {:#?}",
            rows(1)
        );
        let two = rows(2);
        assert!(two[0].contains("Permission required"), "{two:#?}");
        assert!(two[1].contains("Allow once"), "{two:#?}");
        let three = rows(3);
        assert!(three[0].contains("Permission required"), "{three:#?}");
        assert!(three[1].contains("Allow once"), "{three:#?}");
        assert!(
            three[2].contains("y allow"),
            "the hint survives: {three:#?}"
        );
        let four = rows(4);
        assert!(four[0].contains("Permission required"), "{four:#?}");
        assert!(
            four[1].contains("$ edit 30 replacements in src/lib.rs"),
            "the line naming the approved call survives: {four:#?}"
        );
        assert!(four[2].contains("Allow once"), "{four:#?}");
        assert!(four[3].contains("y allow"), "{four:#?}");
        for height in 5..40 {
            let rows = rows(height);
            assert!(
                rows.len() <= height,
                "{height}: the panel is {} rows, {rows:#?}",
                rows.len()
            );
            let text = rows.concat();
            assert!(text.contains("# source: tool_rule"), "{height}: {rows:#?}");
            assert!(
                text.contains("$ edit 30 replacements in src/lib.rs"),
                "{height}: {rows:#?}"
            );
            assert!(text.contains("Allow once"), "{height}: {rows:#?}");
        }
    }

    #[test]
    fn a_member_approval_keeps_its_choices_below_five_rows() {
        let theme = Theme::system(ColorMode::TrueColor, Appearance::Dark, None);
        let prompt = || {
            PermissionPrompt::new(
                "r1".into(),
                "main".into(),
                "leader reason".into(),
                dim_agent_types::MEMBER_APPROVAL_ALLOW.into(),
                serde_json::Value::Null,
                false,
            )
        };
        let mut p = prompt();
        p.set_member(Some(Ok(dim_agent_types::MemberApprovalDescriptorView {
            delegation_id: "d1".into(),
            member: dim_agent_types::MemberApprovalTarget {
                agent_id: "reviewer".into(),
                session_id: "s2".into(),
                branch_id: "main".into(),
            },
            request_id: "a1".into(),
            call: dim_agent_types::ApprovalCallView {
                name: "exec".into(),
                input: serde_json::Map::new(),
                mcp: None,
            },
            reason: "member reason".into(),
        })));
        let rows = |p: &PermissionPrompt, height| -> Vec<String> {
            p.render_sized(80, height, &theme.palette)
                .iter()
                .map(|r| strip(r))
                .collect()
        };
        for height in 0..5 {
            let rows = rows(&p, height);
            assert!(rows.len() <= height, "{height}: {rows:#?}");
        }
        assert!(rows(&p, 0).is_empty(), "{:#?}", rows(&p, 0));
        assert!(
            rows(&p, 1).iter().any(|row| row.contains("Allow once")),
            "one row is the choices: {:#?}",
            rows(&p, 1)
        );
        let two = rows(&p, 2);
        assert!(two[0].contains("Subagent tool approval"), "{two:#?}");
        assert!(two[1].contains("Allow once"), "{two:#?}");
        let three = rows(&p, 3);
        assert!(three[0].contains("Subagent tool approval"), "{three:#?}");
        assert!(three[1].contains("Allow once"), "{three:#?}");
        assert!(three[2].contains("Up/Down scroll"), "{three:#?}");
        let four = rows(&p, 4);
        assert!(four[0].contains("Subagent tool approval"), "{four:#?}");
        assert!(
            four[1].contains("Tool: exec"),
            "the line naming the member's action survives: {four:#?}"
        );
        assert!(four[2].contains("Allow once"), "{four:#?}");
        assert!(four[3].contains("Up/Down scroll"), "{four:#?}");
        let loading = rows(&prompt(), 4);
        assert!(
            loading[0].contains("Subagent tool approval"),
            "{loading:#?}"
        );
        assert!(
            loading[1].contains("Loading member action..."),
            "without the action, the line saying it is loading: {loading:#?}"
        );
        assert!(loading[2].contains("Allow once"), "{loading:#?}");
        assert_eq!(
            rows(&p, 5).len(),
            5,
            "five rows is the smallest full panel: {:#?}",
            rows(&p, 5)
        );
    }

    #[test]
    fn a_member_approval_with_env_shows_target_in_title_body_and_compact_rows() {
        let theme = Theme::system(ColorMode::TrueColor, Appearance::Dark, None);
        for target in ["worker-a", "local"] {
            let mut p = PermissionPrompt::new(
                "r1".into(),
                "main".into(),
                "leader reason".into(),
                dim_agent_types::MEMBER_APPROVAL_ALLOW.into(),
                serde_json::Value::Null,
                false,
            )
            .with_env(Some(target.into()), true);
            p.set_member(Some(Ok(dim_agent_types::MemberApprovalDescriptorView {
                delegation_id: "d1".into(),
                member: dim_agent_types::MemberApprovalTarget {
                    agent_id: "reviewer".into(),
                    session_id: "s2".into(),
                    branch_id: "main".into(),
                },
                request_id: "a1".into(),
                call: dim_agent_types::ApprovalCallView {
                    name: "exec".into(),
                    input: serde_json::Map::new(),
                    mcp: None,
                },
                reason: "member reason".into(),
            })));
            let rows = |height| -> Vec<String> {
                p.render_sized(80, height, &theme.palette)
                    .iter()
                    .map(|r| strip(r))
                    .collect()
            };
            let full = rows(16).join("\n");
            let expected_title = format!("Subagent tool approval [{target}]");
            let expected_line = format!("Target environment: {target}");
            assert!(full.contains(&expected_title), "{full}");
            assert!(full.contains(&expected_line), "{full}");
            assert!(full.contains("Allow once"), "{full}");
            assert!(full.contains("Reject"), "{full}");
            assert!(!full.contains("Allow always"), "{full}");
            assert!(!full.contains("Allow for session"), "{full}");
            assert!(!full.contains("Allow for workspace"), "{full}");
            for height in [2, 3, 4] {
                let compact = rows(height);
                assert!(
                    compact[0].contains(&expected_title),
                    "height={height}: {compact:#?}"
                );
            }
        }
    }

    #[test]
    fn an_approval_box_leads_with_a_sanitized_exec_title_and_falls_back_to_reason() {
        let theme = Theme::system(ColorMode::TrueColor, Appearance::Dark, None);
        let render = |reason: &str, input: serde_json::Value| -> String {
            PermissionPrompt::new(
                "r1".into(),
                "main".into(),
                reason.into(),
                "exec".into(),
                input,
                false,
            )
            .render_sized(80, 20, &theme.palette)
            .iter()
            .map(|row| strip(row))
            .collect::<Vec<_>>()
            .join("\n")
        };

        let titled = render(
            "Run command?",
            serde_json::json!({"command": "echo x", "title": "Deploy the site"}),
        );
        let title_at = titled.find("# Deploy the site").expect("the title leads");
        let command_at = titled.find("$ echo x").expect("the command follows");
        assert!(title_at < command_at, "{titled}");

        let escaped = render(
            "Run command?",
            serde_json::json!({"command": "echo x", "title": "Deploy \u{1b}[31mnow\u{1b}[0m\nsecond line"}),
        );
        assert!(!escaped.contains('\u{1b}'), "{escaped}");
        assert!(escaped.contains("# Deploy now second line"), "{escaped}");

        let blank = render(
            "Review this command",
            serde_json::json!({"command": "echo x", "title": " \n\t "}),
        );
        assert!(blank.contains("# Review this command"), "{blank}");

        let fallback = render("", serde_json::json!({"command": "echo x"}));
        assert!(fallback.contains("# Run exec"), "{fallback}");
    }

    #[test]
    fn an_approval_box_keeps_a_distinct_reason_below_the_title() {
        let theme = Theme::system(ColorMode::TrueColor, Appearance::Dark, None);
        let render = |reason: &str, input: serde_json::Value| -> String {
            PermissionPrompt::new(
                "r1".into(),
                "main".into(),
                reason.into(),
                "exec".into(),
                input,
                false,
            )
            .render_sized(80, 20, &theme.palette)
            .iter()
            .map(|row| strip(row))
            .collect::<Vec<_>>()
            .join("\n")
        };

        let kept = render(
            "The vault requires a second signer",
            serde_json::json!({"command": "echo x", "title": "Deploy the site"}),
        );
        assert!(kept.contains("# Deploy the site"), "{kept}");
        assert!(
            kept.find("# Deploy the site") < kept.find("The vault requires a second signer"),
            "{kept}"
        );
        assert!(
            kept.contains("# The vault requires a second signer"),
            "a distinct safety reason survives under the title: {kept}"
        );

        let sanitized = render(
            "Release \u{1b}[31mkey\u{1b}[0m",
            serde_json::json!({"command": "echo x", "title": "Deploy the site"}),
        );
        assert!(!sanitized.contains('\u{1b}'), "{sanitized}");
        assert!(sanitized.contains("Release key"), "{sanitized}");

        let same = render(
            "Deploy the site",
            serde_json::json!({"command": "echo x", "title": "Deploy the site"}),
        );
        assert_eq!(
            same.matches("# Deploy the site").count(),
            1,
            "a reason identical to the title is not duplicated: {same}"
        );
    }

    #[test]
    fn a_short_panel_windows_the_replacements_and_says_where() {
        let theme = Theme::system(ColorMode::TrueColor, Appearance::Dark, None);
        let edits: Vec<_> = (1..=30)
            .map(|n| serde_json::json!({"oldText": format!("old {n}"), "newText": format!("new {n}")}))
            .collect();
        let mut p = PermissionPrompt::new(
            "r1".into(),
            "main".into(),
            "source: tool_rule".into(),
            "edit".into(),
            serde_json::json!({"path": "src/lib.rs", "edits": edits}),
            true,
        );
        let rows = |p: &PermissionPrompt| -> Vec<String> {
            p.render_sized(80, 12, &theme.palette)
                .iter()
                .map(|r| strip(r))
                .collect()
        };
        let first = rows(&p);
        let text = first.concat();
        assert!(text.contains("replacements 1-"), "{first:#?}");
        assert!(text.contains("of 30"), "{first:#?}");
        assert!(text.contains("1 · old 1 → new 1"), "{first:#?}");
        assert!(
            text.contains("↑↓ scroll"),
            "the hint names the keys: {first:#?}"
        );
        assert!(text.contains("# source: tool_rule"), "{first:#?}");
        assert!(text.contains("Allow once"), "{first:#?}");
        for _ in 0..30 {
            p.handle_key(key(KeyCode::Down));
        }
        let last = rows(&p);
        let text = last.concat();
        assert!(
            text.contains("30 · old 30 → new 30"),
            "the last entry is reachable: {last:#?}"
        );
        assert!(text.contains("of 30"), "{last:#?}");
        assert!(text.contains("# source: tool_rule"), "{last:#?}");
        assert!(text.contains("Allow once"), "{last:#?}");
        assert!(
            !text.contains("1 · old 1 → new 1"),
            "the first entry scrolled away: {last:#?}"
        );
    }

    #[test]
    fn a_single_replacement_needs_no_window() {
        let theme = Theme::system(ColorMode::TrueColor, Appearance::Dark, None);
        let p = PermissionPrompt::new(
            "r1".into(),
            "main".into(),
            "source: tool_rule".into(),
            "edit".into(),
            serde_json::json!({"path": "src/lib.rs", "edits": [
                {"oldText": "old", "newText": "new"},
            ]}),
            false,
        );
        let rows: Vec<String> = p
            .render_sized(80, 12, &theme.palette)
            .iter()
            .map(|r| strip(r))
            .collect();
        let text = rows.concat();
        assert!(text.contains("1 · old → new"), "{rows:#?}");
        assert!(!text.contains("replacements 1-"), "{rows:#?}");
        assert!(!text.contains("↑↓ scroll"), "{rows:#?}");
        assert_eq!(
            rows.len(),
            9,
            "a roomy panel is the one a single replacement drew before: {rows:#?}"
        );
        assert!(rows[2].contains("# source: tool_rule"), "{rows:#?}");
        assert!(
            rows[3].contains("$ edit 1 replacement in src/lib.rs"),
            "{rows:#?}"
        );
        assert!(rows[4].contains("1 · old → new"), "{rows:#?}");
        assert!(rows[6].contains("› Allow once"), "{rows:#?}");
    }

    #[test]
    fn multi_select_collects_two_answers_through_the_review_tab() {
        let mut ask = dinner(true);
        ask.handle_key(key(KeyCode::Char(' ')));
        ask.handle_key(key(KeyCode::Down));
        ask.handle_key(key(KeyCode::Down));
        ask.handle_key(key(KeyCode::Char(' ')));
        ask.handle_key(key(KeyCode::Enter));
        assert!(ask.on_confirm_tab());
        let theme = Theme::system(ColorMode::TrueColor, Appearance::Dark, None);
        let text: Vec<String> = ask
            .render(100, 20, &theme.palette)
            .iter()
            .map(|r| strip(r))
            .collect();
        assert!(
            text.iter().any(|r| r.contains("Hotpot, Fried rice")),
            "{text:#?}"
        );
        match ask.handle_key(key(KeyCode::Enter)) {
            Effect::Answers { answers, .. } => {
                assert_eq!(
                    answers,
                    vec![Answer {
                        question_id: "dinner".into(),
                        selected: vec!["Hotpot".into(), "Fried rice".into()],
                        custom: None
                    }]
                );
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn single_select_enter_advances_and_review_flags_missing_answers() {
        let mut ask = dinner(false);
        ask.set_tab(1);
        assert_eq!(ask.handle_key(key(KeyCode::Enter)), Effect::None);
        assert_eq!(ask.active_tab, 0);
        assert_eq!(ask.missing_tab, Some(0));
        ask.handle_key(key(KeyCode::Char('2')));
        assert!(ask.on_confirm_tab());
        assert!(matches!(
            ask.handle_key(key(KeyCode::Enter)),
            Effect::Answers { .. }
        ));
    }

    #[test]
    fn custom_answer_is_typed_and_saved() {
        let mut ask = dinner(false);
        ask.option_index = 3;
        ask.handle_key(key(KeyCode::Enter));
        assert!(ask.typing);
        for c in "pizza".chars() {
            ask.handle_key(key(KeyCode::Char(c)));
        }
        ask.handle_key(key(KeyCode::Enter));
        assert!(!ask.typing && ask.on_confirm_tab());
        match ask.handle_key(key(KeyCode::Enter)) {
            Effect::Answers { answers, .. } => {
                assert_eq!(
                    answers,
                    vec![Answer {
                        question_id: "dinner".into(),
                        selected: vec![],
                        custom: Some("pizza".into())
                    }]
                );
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn ask_user_panel_rows_match_the_reference() {
        let theme = Theme::system(ColorMode::TrueColor, Appearance::Dark, None);
        let ask = dinner(true);
        let text: Vec<String> = ask
            .render(100, 20, &theme.palette)
            .iter()
            .map(|r| strip(r))
            .collect();
        assert!(
            text[1].contains("›   Dinner     Confirm") && text[1].trim_end().ends_with("1/2 │")
        );
        assert!(text[3].contains("What should we eat tonight?"));
        assert!(text[5].contains("› 1 [ ] Hotpot"));
        assert!(text[6].contains("        Takes longer"));
        assert!(text[7].contains("  2 [ ] Ramen"));
        assert!(text[9].contains("  4 [ ] Type your own answer"));
        assert!(text.last().unwrap().ends_with(
            "─ ↑↓ move · Space toggle · Enter next · Tab/←→ switch · / commands · Esc decline ─╯"
        ));
        let narrow = ask.render(56, 18, &theme.palette);
        assert!(
            strip(narrow.last().unwrap())
                .contains("Space toggle · Tab next · / commands · Esc decline")
        );
        assert!(
            narrow
                .iter()
                .all(|row| crate::ui::text::display_width(&strip(row)) <= 56)
        );
        let tight = ask.render(48, 18, &theme.palette);
        assert!(
            tight
                .iter()
                .all(|row| crate::ui::text::display_width(&strip(row)) <= 48)
        );
        let mut ask = dinner(false);
        ask.call.questions[0].header = Some("Dinner selection for the whole team".into());
        for width in [24, 32, 40] {
            let rows = ask.render(width, 12, &theme.palette);
            assert!(rows.iter().all(|row| visible_width(row) <= width));
            assert!(strip(&rows[1]).contains("1/2"));
            ask.handle_key(key(KeyCode::Tab));
            let rows = ask.render(width, 12, &theme.palette);
            assert!(rows.iter().all(|row| visible_width(row) <= width));
            assert!(strip(&rows[1]).contains(t("Confirm")));
            assert!(strip(&rows[1]).contains("2/2"));
            ask.handle_key(key(KeyCode::BackTab));
        }
    }

    #[test]
    fn the_typed_answer_edits_like_the_composer_and_carries_the_caret() {
        let theme = Theme::system(ColorMode::TrueColor, Appearance::Dark, None);
        let mut ask = dinner(false);
        for _ in 0..3 {
            ask.handle_key(key(KeyCode::Down));
        }
        for c in "面条".chars() {
            ask.handle_key(key(KeyCode::Char(c)));
        }
        ask.handle_key(key(KeyCode::Left));
        ask.paste("牛肉\n");
        assert_eq!(ask.draft.text(), "面牛肉 条");
        let rows: Vec<String> = ask
            .render(100, 20, &theme.palette)
            .iter()
            .map(|r| strip(r))
            .collect();
        let (row, column) = ask.cursor(100, 20).unwrap();
        assert!(rows[row].contains("面牛肉 条"), "{rows:?}");
        let value = rows[row].find("面").unwrap();
        assert_eq!(column, display_width(&rows[row][..value]) + 7);
        assert!(!rows.concat().contains('▌'));
        ask.handle_key(key(KeyCode::Enter));
        assert!(ask.cursor(100, 20).is_none());
        assert_eq!(ask.custom_answers["dinner"], "面牛肉 条");

        let mut ask = dinner(true);
        ask.handle_key(key(KeyCode::Char(' ')));
        for _ in 0..3 {
            ask.handle_key(key(KeyCode::Down));
        }
        ask.handle_key(key(KeyCode::Char('饺')));
        let text = strip(&ask.render(100, 20, &theme.palette).concat());
        assert!(text.contains("[x] Hotpot") && text.contains("[x] Type your own answer"));
        ask.handle_key(key(KeyCode::Esc));
        assert!(!ask.typing);
        assert_eq!(ask.collect().unwrap()[0].custom.as_deref(), Some("饺"));
        ask.handle_key(key(KeyCode::Enter));
        ask.handle_key(key(KeyCode::Backspace));
        assert!(!ask.custom_answers.contains_key("dinner"));
        ask.handle_key(key(KeyCode::Char('面')));
        ask.handle_key(key(KeyCode::Enter));
        assert!(!ask.typing && ask.on_confirm_tab());

        let mut ask = dinner(false);
        ask.call.questions[0].allow_custom = false;
        for _ in 0..5 {
            ask.handle_key(key(KeyCode::Down));
        }
        ask.handle_key(key(KeyCode::Char('x')));
        assert!(!ask.typing);
        let text = ask.render(100, 20, &theme.palette).concat();
        assert!(!text.contains("Type your own answer"));
    }

    #[test]
    fn exit_confirm_defaults_to_stay() {
        let mut exit = ExitConfirm::new(ExitReason::AgentRunning);
        assert_eq!(exit.handle_key(key(KeyCode::Enter)), Effect::Close);
        assert_eq!(exit.handle_key(key(KeyCode::Char('y'))), Effect::Exit);
        exit.handle_key(key(KeyCode::Left));
        assert_eq!(exit.handle_key(key(KeyCode::Enter)), Effect::Exit);
    }

    #[test]
    fn permission_prompt_renders_target_environment_badge() {
        let theme = Theme::system(ColorMode::Ansi16, Appearance::Dark, None);
        let prompt = PermissionPrompt::new(
            "req-1".into(),
            "main".into(),
            "command needs approval".into(),
            "exec".into(),
            serde_json::json!({ "command": "ls -la" }),
            false,
        )
        .with_env(Some("gpu-box".into()), true);
        let rendered = strip(&prompt.render_sized(80, 12, &theme.palette).join("\n"));
        assert!(
            rendered.contains("Permission required [gpu-box]"),
            "rendered prompt should show target env badge: {rendered}"
        );
    }

    #[test]
    fn permission_prompt_omits_session_file_grant_for_remote_or_unverified_env() {
        let remote = PermissionPrompt::new(
            "req-r".into(),
            "main".into(),
            "write outside workspace".into(),
            "write".into(),
            serde_json::json!({ "path": "/tmp/out.txt" }),
            false,
        )
        .with_env(Some("e2b-1".into()), true);
        assert!(!remote.actions.contains(&PermissionAction::AllowSession));
        assert!(
            remote
                .grant(crate::model::session::GrantScope::Session)
                .is_none()
        );

        let unverified = PermissionPrompt::new(
            "req-u".into(),
            "main".into(),
            "read outside workspace".into(),
            "read".into(),
            serde_json::json!({ "path": "/tmp/in.txt" }),
            false,
        )
        .with_env(None, true);
        assert!(!unverified.actions.contains(&PermissionAction::AllowSession));
        assert!(
            unverified
                .grant(crate::model::session::GrantScope::Session)
                .is_none()
        );

        let verified_local = PermissionPrompt::new(
            "req-l".into(),
            "main".into(),
            "write outside workspace".into(),
            "write".into(),
            serde_json::json!({ "path": "/tmp/out.txt" }),
            false,
        )
        .with_env(Some("local".into()), true);
        assert!(
            verified_local
                .actions
                .contains(&PermissionAction::AllowSession)
        );
        assert!(
            verified_local
                .grant(crate::model::session::GrantScope::Session)
                .is_some()
        );

        let legacy = PermissionPrompt::new(
            "req-legacy".into(),
            "main".into(),
            "write outside workspace".into(),
            "write".into(),
            serde_json::json!({ "path": "/tmp/out.txt" }),
            false,
        )
        .with_env(None, false);
        assert!(legacy.actions.contains(&PermissionAction::AllowSession));
        assert!(
            legacy
                .grant(crate::model::session::GrantScope::Session)
                .is_some()
        );
    }

    #[test]
    fn request_resource_access_offers_session_workspace_and_reject_only() {
        let mut prompt = PermissionPrompt::new(
            "req-res".into(),
            "main".into(),
            "Grant read access to directory /data: inspect dataset".into(),
            dim_agent_capabilities::workspace_tools::REQUEST_RESOURCE_ACCESS_TOOL.into(),
            serde_json::json!({
                "path": "/data",
                "kind": "dir",
                "mode": "read",
                "reason": "inspect dataset"
            }),
            false,
        )
        .with_env(None, true);
        assert_eq!(
            prompt.actions,
            vec![
                PermissionAction::AllowSession,
                PermissionAction::AllowWorkspace,
                PermissionAction::Reject,
            ]
        );
        assert!(matches!(
            prompt.handle_key(key(KeyCode::Char('y'))),
            Effect::Approval {
                allow: true,
                grant: Some(crate::model::session::GrantRequest {
                    scope: crate::model::session::GrantScope::Session,
                    ..
                }),
                ..
            }
        ));
        prompt.handle_key(key(KeyCode::Right));
        assert!(matches!(
            prompt.handle_key(key(KeyCode::Enter)),
            Effect::Approval {
                allow: true,
                grant: Some(crate::model::session::GrantRequest {
                    scope: crate::model::session::GrantScope::Workspace,
                    ..
                }),
                ..
            }
        ));
    }

    #[test]
    fn permission_prompt_shows_resolved_grant_path_only_when_it_differs() {
        use dim_agent_types::grant::{GrantKind, GrantMode, SessionGrant};
        let theme = Theme::system(ColorMode::Ansi16, Appearance::Dark, None);
        let long_target =
            "/private/var/folders/3x/9k2l0v8s6w1234567890abcdef0000gn/T/outside/real-secret.txt";

        let symlink_write = PermissionPrompt::new(
            "req-sym".into(),
            "main".into(),
            "PreToolUse hook asked for review".into(),
            "write".into(),
            serde_json::json!({ "path": "./data", "content": "x" }),
            false,
        )
        .with_env(Some("local".into()), true)
        .with_grant(Some(SessionGrant {
            path: std::path::PathBuf::from(long_target),
            kind: GrantKind::File,
            mode: GrantMode::Write,
        }));
        let rendered_lines: Vec<String> = symlink_write
            .render_sized(80, 12, &theme.palette)
            .iter()
            .map(|row| strip(row))
            .collect();
        let joined_without_borders: String = rendered_lines
            .iter()
            .filter_map(|row| row.strip_prefix("│ ").and_then(|s| s.strip_suffix(" │")))
            .map(str::trim)
            .collect::<Vec<_>>()
            .join("");
        assert!(
            joined_without_borders.contains(&format!("Resolves to: {long_target}")),
            "long resolved path must wrap without dropping the filename: {rendered_lines:#?}"
        );
        for height in 0..=12 {
            let rows = symlink_write.render_sized(80, height, &theme.palette);
            assert!(
                rows.len() <= height,
                "height {height}: rendered {} rows",
                rows.len()
            );
        }
        let compact = strip(
            &symlink_write
                .render_sized(120, 4, &theme.palette)
                .join("\n"),
        );
        assert!(
            compact.contains(&format!("Resolves to: {long_target}")),
            "compact height-4 card must preserve the resolved path: {compact}"
        );

        let auto_review_edit = PermissionPrompt::new(
            "req-edit".into(),
            "main".into(),
            "[medium risk] Modifies file behind symlink".into(),
            "edit".into(),
            serde_json::json!({ "path": "./link.rs", "oldText": "a", "newText": "b" }),
            false,
        )
        .with_grant(Some(SessionGrant {
            path: std::path::PathBuf::from("/outside/real.rs"),
            kind: GrantKind::File,
            mode: GrantMode::Write,
        }));
        let rendered = strip(
            &auto_review_edit
                .render_sized(90, 14, &theme.palette)
                .join("\n"),
        );
        assert!(
            rendered.contains("Resolves to: /outside/real.rs"),
            "{rendered}"
        );
        assert!(rendered.contains("1 · a → b"), "{rendered}");

        let resource = PermissionPrompt::new(
            "req-res".into(),
            "main".into(),
            "Hook replaced reason".into(),
            dim_agent_capabilities::workspace_tools::REQUEST_RESOURCE_ACCESS_TOOL.into(),
            serde_json::json!({
                "path": "./data",
                "kind": "dir",
                "mode": "read",
                "reason": "inspect"
            }),
            false,
        )
        .with_grant(Some(SessionGrant {
            path: std::path::PathBuf::from("/outside/real-dir"),
            kind: GrantKind::Dir,
            mode: GrantMode::Read,
        }));
        let rendered = strip(&resource.render_sized(90, 12, &theme.palette).join("\n"));
        assert!(
            rendered.contains("Resolves to: /outside/real-dir"),
            "{rendered}"
        );

        let sanitized = PermissionPrompt::new(
            "req-ansi".into(),
            "main".into(),
            "Hook replaced reason".into(),
            "read".into(),
            serde_json::json!({ "path": "./data" }),
            false,
        )
        .with_grant(Some(SessionGrant {
            path: std::path::PathBuf::from("/outside/\u{1b}]0;pwn\u{7}secret.txt"),
            kind: GrantKind::File,
            mode: GrantMode::Read,
        }));
        let rendered = strip(&sanitized.render_sized(90, 12, &theme.palette).join("\n"));
        assert!(
            rendered.contains("Resolves to: /outside/secret.txt"),
            "{rendered}"
        );
        assert!(!rendered.contains("pwn"), "{rendered}");

        let matching = PermissionPrompt::new(
            "req-same".into(),
            "main".into(),
            "Hook replaced reason".into(),
            "write".into(),
            serde_json::json!({ "path": "/outside/same.txt" }),
            false,
        )
        .with_grant(Some(SessionGrant {
            path: std::path::PathBuf::from("/outside/same.txt"),
            kind: GrantKind::File,
            mode: GrantMode::Write,
        }));
        let rendered = strip(&matching.render_sized(90, 12, &theme.palette).join("\n"));
        assert!(!rendered.contains("Resolves to:"), "{rendered}");

        let trailing_slash = PermissionPrompt::new(
            "req-dir".into(),
            "main".into(),
            "Hook replaced reason".into(),
            dim_agent_capabilities::workspace_tools::REQUEST_RESOURCE_ACCESS_TOOL.into(),
            serde_json::json!({
                "path": "/outside/dir/",
                "kind": "dir",
                "mode": "read",
                "reason": "inspect"
            }),
            false,
        )
        .with_grant(Some(SessionGrant {
            path: std::path::PathBuf::from("/outside/dir"),
            kind: GrantKind::Dir,
            mode: GrantMode::Read,
        }));
        let rendered = strip(
            &trailing_slash
                .render_sized(90, 12, &theme.palette)
                .join("\n"),
        );
        assert!(!rendered.contains("Resolves to:"), "{rendered}");

        let absent = PermissionPrompt::new(
            "req-none".into(),
            "main".into(),
            "Remote write".into(),
            "write".into(),
            serde_json::json!({ "path": "./data" }),
            false,
        )
        .with_env(Some("e2b-1".into()), true);
        let rendered = strip(&absent.render_sized(90, 12, &theme.palette).join("\n"));
        assert!(!rendered.contains("Resolves to:"), "{rendered}");

        for (input, grant_path, expected) in [
            (r"C:\work\note.txt", r"\\?\C:\work\note.txt", None),
            (r"C:", r"\\?\C:\", Some(r"C:\")),
            (r"//server/share/dir", r"\\?\unc\server\share\dir", None),
            (r"c:/Work/Dir///", r"\\?\C:\work\dir", None),
            (r"\\?\C:\work\note.txt", r"C:\work\note.txt", None),
            (r"\\SERVER\Share/dir/", r"\\?\UNC\server\share\dir", None),
            (
                r"C:\work\link.txt",
                r"\\?\C:\outside\Real.txt",
                Some(r"C:\outside\Real.txt"),
            ),
            (
                r".\link.txt",
                r"\\?\UNC\server\share\real.txt",
                Some(r"\\server\share\real.txt"),
            ),
            (
                r".\link.txt",
                r"\\?\Volume{abc}\real.txt",
                Some(r"\\?\Volume{abc}\real.txt"),
            ),
            (
                "/outside/Same.txt",
                "/outside/same.txt",
                Some("/outside/same.txt"),
            ),
            (r"/outside/a\b", "/outside/a/b", Some("/outside/a/b")),
        ] {
            let prompt = PermissionPrompt::new(
                "req-path".into(),
                "main".into(),
                "Hook replaced reason".into(),
                "write".into(),
                serde_json::json!({ "path": input }),
                false,
            )
            .with_grant(Some(SessionGrant {
                path: std::path::PathBuf::from(grant_path),
                kind: GrantKind::File,
                mode: GrantMode::Write,
            }));
            let rendered = strip(&prompt.render_sized(100, 12, &theme.palette).join("\n"));
            match expected {
                Some(path) => assert!(
                    rendered.contains(&format!("Resolves to: {path}")),
                    "{rendered}"
                ),
                None => assert!(!rendered.contains("Resolves to:"), "{rendered}"),
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn permission_prompt_omits_matching_windows_canonical_path() {
        use dim_agent_types::grant::{GrantKind, GrantMode, SessionGrant};
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("note.txt");
        std::fs::write(&file, "a").unwrap();
        let canonical = std::fs::canonicalize(&file).unwrap();
        let input = canonical.to_str().unwrap().strip_prefix(r"\\?\").unwrap();
        let prompt = PermissionPrompt::new(
            "req-win".into(),
            "main".into(),
            "Hook replaced reason".into(),
            "write".into(),
            serde_json::json!({ "path": input }),
            false,
        )
        .with_grant(Some(SessionGrant {
            path: canonical,
            kind: GrantKind::File,
            mode: GrantMode::Write,
        }));
        let theme = Theme::system(ColorMode::Ansi16, Appearance::Dark, None);
        let rendered = strip(&prompt.render_sized(140, 12, &theme.palette).join("\n"));
        assert!(!rendered.contains("Resolves to:"), "{rendered}");
    }
}
