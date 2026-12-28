use super::*;

pub(super) struct PendingPrompt {
    pub(super) request: u64,
    pub(super) field: PromptField,
    pub(super) draft: Option<editor::Draft>,
}

pub(super) struct Suggestion {
    pub(super) turn_id: String,
    pub(super) text: String,
}

pub(super) struct ManagementDraft {
    pub(super) area: Area,
    pub(super) target: WriteTarget,
    pub(super) draft: editor::Draft,
    pub(super) seed: Option<serde_json::Value>,
}

pub(super) fn reported_note(result: &ManagementResult) -> Option<&str> {
    match result {
        ManagementResult::View { note, .. } => note.as_deref(),
        ManagementResult::Applied { note, .. } => note.as_deref(),
        ManagementResult::Detail(_) | ManagementResult::Refused(_) => None,
    }
}

pub(super) fn retry_invocation(invocation: &str, program: &str, address: Option<&str>) -> String {
    let Some(address) = address else {
        return invocation.to_owned();
    };
    let tail = invocation.strip_prefix(program).unwrap_or("");
    format!(
        "{program} --target {}{tail}",
        crate::client::shell_word(address)
    )
}

pub(super) fn management_notice(line: &str, read_error: Option<&str>) -> String {
    let line = crate::sanitize::safe_line(line);
    match read_error {
        Some(error) => format!("{line} {}", crate::sanitize::safe_line(error)),
        None => line,
    }
}

pub(super) struct ForkAsk {
    pub(super) at: u64,
    pub(super) text: String,
    pub(super) before: Option<String>,
    pub(super) create: bool,
    pub(super) timeline: Option<Box<TimelinePanel>>,
}

impl ForkAsk {
    pub(super) fn handle_key(&mut self, key: KeyEvent) -> Effect {
        match key.code {
            KeyCode::Up | KeyCode::Down | KeyCode::Tab | KeyCode::BackTab => {
                self.create.toggle();
                Effect::None
            }
            KeyCode::Enter if self.create => Effect::Fork,
            KeyCode::Enter | KeyCode::Esc => Effect::Close,
            KeyCode::Char('y' | 'Y' | '1') if key.mods == Modifiers::NONE => Effect::Fork,
            KeyCode::Char('n' | 'N' | '2') if key.mods == Modifiers::NONE => Effect::Close,
            _ => Effect::None,
        }
    }

    pub(super) fn render(&self, width: usize, rows: usize, p: &Palette) -> Vec<String> {
        use crate::ui::render::panel::{bordered, choices};
        let inner = width.saturating_sub(4).max(1);
        let question = match &self.before {
            Some(message) => tf(
                "Fork the session before “{message}”?",
                &[("message", &crate::sanitize::safe_line(message))],
            ),
            None => t("Fork the session after the last turn?").to_owned(),
        };
        let mut body = wrap_words(&question, inner);
        let mut hints = wrap_words(t("↑↓ select · Enter confirm · Esc cancel"), inner);
        if body.len() + 4 + hints.len() > rows {
            hints.clear();
        }
        let body_rows = rows.saturating_sub(4 + hints.len());
        if body.len() > body_rows {
            body.truncate(body_rows);
            if let Some(last) = body.last_mut() {
                *last = truncate_cells(&format!("{last} …"), inner);
            }
        }
        let explanation = wrap_words(
            t("Creates a new session; the current session stays unchanged."),
            inner,
        );
        if body.len() + 1 + explanation.len() <= body_rows {
            body.push(String::new());
            body.extend(explanation);
        }
        let mut content: Vec<String> = body.iter().map(|line| fg(line, &p.text)).collect();
        for (index, label) in [t("1. Create fork"), t("2. Cancel")].iter().enumerate() {
            content.push(choices(
                &[truncate_cells(label, inner.saturating_sub(2))],
                if self.create == (index == 0) { 0 } else { 1 },
                p,
            ));
        }
        content.extend(hints.into_iter().map(|line| fg(&line, &p.muted)));
        bordered(
            &content,
            width,
            None,
            &p.border,
            Some(t("Fork session")),
            None,
        )
    }
}

pub(super) struct PendingDelivery {
    pub(super) draft: Arc<PreparedDraft>,
    pub(super) in_flight: bool,
}

pub(super) struct PreparingDraft {
    pub(super) original: Vec<DraftPart>,
    pub(super) session: Origin,
    pub(super) line: String,
    pub(super) cancel: tokio_util::sync::CancellationToken,
}

pub(super) struct DeviceDraft {
    pub(super) line: Option<String>,
    pub(super) opening: Option<LineDraft>,
    pub(super) line_title: LineTitleDraft,
    pub(super) composer: Option<SavedDraft>,
    pub(super) question: Option<AskUserPrompt>,
}

pub(super) struct LineTitleDraft {
    pub(super) input: crate::ui::line_input::LineInput,
    pub(super) focus: LineField,
}

impl LineTitleDraft {
    pub(super) fn new() -> Self {
        Self {
            input: crate::ui::line_input::LineInput::new(""),
            focus: LineField::Task,
        }
    }

    pub(super) fn snapshot(&self) -> LineTitleSnapshot {
        LineTitleSnapshot {
            text: self.input.text().to_owned(),
            cursor: self.input.cursor(),
            focus: self.focus,
        }
    }

    pub(super) fn from_snapshot(snapshot: LineTitleSnapshot) -> Self {
        Self {
            input: crate::ui::line_input::LineInput::with_cursor(&snapshot.text, snapshot.cursor),
            focus: snapshot.focus,
        }
    }

    pub(super) fn clear(&mut self) {
        self.input.clear();
        self.focus = LineField::Task;
    }

    pub(super) fn is_empty(&self) -> bool {
        self.input.is_empty()
    }

    pub(super) fn text(&self) -> &str {
        self.input.text()
    }

    pub(super) fn toggle(&mut self) {
        self.focus = match self.focus {
            LineField::Task => LineField::Title,
            LineField::Title => LineField::Task,
        };
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent) -> bool {
        self.input.handle_key(key)
    }

    pub(super) fn paste(&mut self, text: &str) -> bool {
        self.input.paste_raw_line_breaks(text)
    }

    pub(super) fn view(&self, width: usize) -> (String, usize) {
        self.input.view_showing_line_breaks(width)
    }
}

pub(super) fn validate_branch_title(raw: &str) -> Result<Option<String>, String> {
    if raw
        .chars()
        .any(|c| matches!(c, '\r' | '\n' | '\u{0085}' | '\u{2028}' | '\u{2029}'))
    {
        return Err(t("Line title must be a single line").to_owned());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > dim_agent_types::BRANCH_TITLE_LIMIT {
        return Err(tf(
            "Line title must be at most {limit} characters",
            &[("limit", &dim_agent_types::BRANCH_TITLE_LIMIT.to_string())],
        ));
    }
    debug_assert!(dim_agent_types::is_valid_branch_title(trimmed));
    Ok(Some(trimmed.to_owned()))
}

pub(super) struct LineDraft {
    pub(super) session_id: String,
    pub(super) projection_id: u64,
    pub(super) parent: String,
    pub(super) at: u64,
    pub(super) message_number: Option<usize>,
}

impl LineDraft {
    pub(super) fn snapshot(&self) -> LineDraftSnapshot {
        LineDraftSnapshot {
            session_id: self.session_id.clone(),
            projection_id: self.projection_id,
            parent: self.parent.clone(),
            at: self.at,
            message_number: self.message_number,
        }
    }

    pub(super) fn from_snapshot(snapshot: LineDraftSnapshot) -> Self {
        Self {
            session_id: snapshot.session_id,
            projection_id: snapshot.projection_id,
            parent: snapshot.parent,
            at: snapshot.at,
            message_number: snapshot.message_number,
        }
    }
}

pub(super) const OVERLAY_PALETTE_WIDTH: usize = 80;
pub(super) const OVERLAY_LIST_WIDTH: usize = 100;
pub(super) const OVERLAY_MAX_ROWS: usize = 30;
pub(super) const FULLSCREEN_COMPOSER_ROWS: usize = 3;

pub(super) const LIVE_PANEL_MAX_ROWS: usize = 18;
pub(super) const OVERLAY_MIN_ROWS: usize = 6;
pub(super) const OVERLAY_VERTICAL_MARGIN_ROWS: usize = 2;
pub(super) const SPACER_ROWS: usize = 1;

pub(super) fn live_panel_rows(
    live_budget: usize,
    composer_rows: usize,
    status_rows: usize,
) -> usize {
    live_budget
        .saturating_sub(composer_rows + SPACER_ROWS + status_rows)
        .min(LIVE_PANEL_MAX_ROWS)
}

pub(super) fn overlay_panel_rows(terminal_rows: usize, composer_rows: usize) -> usize {
    terminal_rows
        .saturating_sub(
            composer_rows
                + SPACER_ROWS
                + OVERLAY_VERTICAL_MARGIN_ROWS
                + OVERLAY_VERTICAL_MARGIN_ROWS,
        )
        .max(OVERLAY_MIN_ROWS)
        .min(terminal_rows.saturating_sub(composer_rows + OVERLAY_VERTICAL_MARGIN_ROWS))
        .min(OVERLAY_MAX_ROWS)
}

pub(super) const HISTORY_WINDOW: usize = 100;

pub(super) enum ClipboardRead {
    Native(std::sync::mpsc::Receiver<crate::Result<crate::media::clipboard::Source>>),
    Terminal(crate::media::clipboard::terminal::Read),
}

pub(super) struct SendNow {
    pub(super) line: String,
    pub(super) session: Origin,
    pub(super) submit_cancelled: bool,
    pub(super) draft_lost: bool,
    pub(super) at: usize,
    pub(super) draft: Option<Box<SavedDraft>>,
    pub(super) in_composer: bool,
    pub(super) restore_on_return: bool,
}

pub(super) enum ComposerTarget {
    Message,
    Line(Option<String>),
}

pub(super) struct ImageRead {
    pub(super) plan: Vec<crate::ui::composer::PlannedFile>,
    pub(super) receive:
        std::sync::mpsc::Receiver<Result<Vec<Option<crate::media::images::Attached>>, String>>,
}

pub(super) enum Prompt {
    Devices(Box<DevicePanel>),
    Sessions(Box<SessionsPanel>),
    Tasks(TasksPanel),
    Lines(Box<LinesPanel>),
    Timeline(Box<TimelinePanel>),
    Queue(QueuePanel),
    Export(ListPanel),
    Report(Box<report_panel::Panel>),
    Fork(ForkAsk),
    Models(Box<ModelsPanel>),
    Providers(Box<ProvidersPanel>),
    Plugins(PluginsPanel),
    Runtime(RuntimePanel),
    Management(Box<ManagementPanel>),
    Login(Box<OauthView>),
    Approvals(ApprovalsPanel),
    Theme(ThemePanel),
    Language(LanguagePanel),
    Env(EnvPanel),
    Settings(Box<SettingsPanel>),
    RemoteAccess(Box<super::remote_access::RemoteAccess>),
    AutoReview(Box<crate::ui::auto_review_panel::AutoReviewPanel>),
    Exit(ExitConfirm),
    Upgrade(UpgradeDialog),
    Permission(PermissionPrompt),
    Ask(AskUserPrompt),
    Effort(EffortPrompt),
}

impl App {
    pub(super) fn has_active_draft(&self) -> bool {
        self.composer.has_draft() || self.line_draft.is_some() || !self.line_title.is_empty()
    }

    pub(super) fn has_stashed_draft(&self) -> bool {
        self.palette_stash.is_some() || self.palette_line_stash.is_some()
    }

    pub(super) fn has_detached_send_now_draft(&self) -> bool {
        self.send_now
            .as_ref()
            .is_some_and(|pending| !pending.in_composer && pending.draft.is_some())
    }

    pub(super) fn detach_send_now_for_overlay(&mut self) -> bool {
        let Some(pending) = &mut self.send_now else {
            return false;
        };
        if !pending.in_composer {
            return false;
        }
        pending.in_composer = false;
        pending.restore_on_return = true;
        true
    }

    pub(super) fn leave_send_now_composer(&mut self) {
        if let Some(pending) = &mut self.send_now
            && pending.in_composer
        {
            pending.in_composer = false;
            self.composer.clear_saved_draft();
        }
    }

    pub(super) fn keep_send_now_draft(&mut self, draft: Option<Box<SavedDraft>>) {
        let Some(draft) = draft else {
            return;
        };
        self.unsent_send_now.push_back(*draft);
        self.restore_stashed_draft();
    }

    pub(super) fn take_stashed_draft(
        &mut self,
    ) -> Option<(Option<SavedDraft>, Option<LineDraft>, LineTitleDraft)> {
        if !self.has_stashed_draft() {
            return None;
        }
        let composer = self.palette_stash.take();
        let (opening, line_title) = self
            .palette_line_stash
            .take()
            .unwrap_or((None, LineTitleDraft::new()));
        Some((composer, opening, line_title))
    }

    pub(super) fn clear_stashed_draft(&mut self) {
        self.palette_stash = None;
        self.palette_line_stash = None;
    }

    pub(super) fn save_device_draft(&mut self) -> Option<DeviceDraft> {
        self.retain_preparing_draft();
        let (composer, opening, line_title) = self
            .take_stashed_draft()
            .or_else(|| {
                self.send_now
                    .as_mut()
                    .filter(|pending| !pending.in_composer)
                    .and_then(|pending| {
                        pending.restore_on_return = false;
                        pending
                            .draft
                            .take()
                            .map(|d| (Some(*d), None, LineTitleDraft::new()))
                    })
            })
            .or_else(|| {
                self.unsent_send_now
                    .pop_front()
                    .map(|d| (Some(d), None, LineTitleDraft::new()))
            })
            .unwrap_or_else(|| {
                if let Some(pending) = &mut self.send_now
                    && pending.in_composer
                {
                    pending.in_composer = false;
                    pending.draft = None;
                }
                (
                    self.composer.take_draft(),
                    self.line_draft.take(),
                    std::mem::replace(&mut self.line_title, LineTitleDraft::new()),
                )
            });
        let saved = DeviceDraft {
            line: self.snapshot.as_ref().map(|s| s.focus.clone()),
            opening,
            line_title,
            composer,
            question: self.question_stash.take(),
        };
        (saved.composer.is_some()
            || saved.opening.is_some()
            || !saved.line_title.is_empty()
            || saved.question.is_some())
        .then_some(saved)
    }

    pub(super) fn restore_device_draft(&mut self, saved: DeviceDraft) {
        if let Some(mut opening) = saved.opening
            && let Some(snapshot) = &self.snapshot
        {
            opening.projection_id = snapshot.projection_id;
            self.line_draft = Some(opening);
        }
        if let Some(draft) = saved.composer {
            self.composer.put_draft(draft);
        }
        self.line_title = saved.line_title;
        self.sync_line_title();
        if let Some(Prompt::Ask(current)) = &mut self.prompt
            && let Some(saved) = saved.question
            && current.call == saved.call
        {
            *current = saved;
        }
    }

    pub(super) fn open_palette(&mut self) {
        if self.has_stashed_draft() && self.has_active_draft() {
            self.set_notice(t(
                "Two drafts are still here; clear one before opening the command palette.",
            ));
            return;
        }
        self.palette_return = None;
        self.pending_menu_return = None;
        if self.detach_send_now_for_overlay() {
            self.composer.clear();
        }
        let composer = self.composer.take_draft();
        let opening = self.line_draft.take();
        let line_title = std::mem::replace(&mut self.line_title, LineTitleDraft::new());
        if let Some(draft) = composer {
            self.palette_stash = Some(draft);
        }
        if opening.is_some() || !line_title.is_empty() {
            self.palette_line_stash = Some((opening, line_title));
        }
        self.dismiss_suggestion();
        self.composer.set_command_draft("/");
    }

    pub(super) fn update_blocked(&self) -> Option<Blocked> {
        if !self.daemon_can_drain && (self.shell.is_some() || self.busy_reason().is_some()) {
            return Some(Blocked::Busy);
        }
        if self.switches.any() {
            return Some(Blocked::Switch);
        }
        let waiting = !self.session_id.is_empty()
            && self.snapshot.as_ref().is_none_or(|snapshot| {
                snapshot.lines.is_empty()
                    || snapshot.lines.iter().any(|line| {
                        matches!(
                            line.state,
                            LineState::Main | LineState::Waiting | LineState::Working
                        ) && line.running.is_none()
                    })
            });
        waiting.then_some(Blocked::Session)
    }

    pub(super) fn capture_update_drafts(&mut self) -> Option<UpdateDrafts> {
        self.retain_preparing_draft();
        let composer = self.composer.clone_draft().map(|draft| draft.snapshot());
        let line_draft = self.line_draft.as_ref().map(LineDraft::snapshot);
        let line_title = (!self.line_title.is_empty() || self.line_title.focus == LineField::Title)
            .then(|| self.line_title.snapshot());
        let palette_stash = self.palette_stash.as_ref().map(SavedDraft::snapshot);
        let palette_line_stash =
            self.palette_line_stash
                .as_ref()
                .map(|(opening, title)| PaletteLineStashSnapshot {
                    line_draft: opening.as_ref().map(LineDraft::snapshot),
                    line_title: (!title.is_empty() || title.focus == LineField::Title)
                        .then(|| title.snapshot()),
                });
        let mut unsent_send_now: Vec<DraftSnapshot> = self
            .unsent_send_now
            .iter()
            .map(SavedDraft::snapshot)
            .collect();
        if let Some(pending) = &self.send_now
            && !pending.in_composer
            && let Some(draft) = pending.draft.as_deref()
        {
            if pending.restore_on_return {
                unsent_send_now.insert(0, draft.snapshot());
            } else {
                unsent_send_now.push(draft.snapshot());
            }
        }
        let drafts = UpdateDrafts {
            composer,
            line_draft,
            line_title,
            palette_stash,
            palette_line_stash,
            unsent_send_now,
        };
        (!drafts.is_empty()).then_some(drafts)
    }

    pub(super) fn restore_update_drafts(&mut self, drafts: UpdateDrafts) {
        if let Some(composer) = drafts.composer {
            self.composer
                .put_draft_at_cursor(SavedDraft::from_snapshot(composer));
        }
        self.line_draft = drafts.line_draft.and_then(|opening| {
            (!self.session_id.is_empty() && opening.session_id == self.session_id)
                .then(|| LineDraft::from_snapshot(opening))
        });
        if let Some(title) = drafts.line_title
            && (self.line_draft.is_some() || self.branch_command_active())
        {
            self.line_title = LineTitleDraft::from_snapshot(title);
        }
        if let Some(stashed) = drafts.palette_stash {
            self.palette_stash = Some(SavedDraft::from_snapshot(stashed));
        }
        if let Some(stashed_line) = drafts.palette_line_stash {
            let opening = stashed_line.line_draft.and_then(|opening| {
                (!self.session_id.is_empty() && opening.session_id == self.session_id)
                    .then(|| LineDraft::from_snapshot(opening))
            });
            let branch_cmd_stashed = self
                .palette_stash
                .as_ref()
                .is_some_and(SavedDraft::is_branch_command);
            let title = stashed_line
                .line_title
                .filter(|_| opening.is_some() || branch_cmd_stashed)
                .map(LineTitleDraft::from_snapshot)
                .unwrap_or_else(LineTitleDraft::new);
            if opening.is_some() || !title.is_empty() || title.focus == LineField::Title {
                self.palette_line_stash = Some((opening, title));
            }
        }
        self.unsent_send_now.extend(
            drafts
                .unsent_send_now
                .into_iter()
                .map(SavedDraft::from_snapshot),
        );
        if !self.has_active_draft() {
            self.restore_stashed_draft();
        }
        self.sync_line_title();
    }

    pub(super) fn sync_prompt(&mut self) {
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        let approval = snapshot.approvals.iter().find(|a| {
            !self
                .answered
                .contains(&(a.branch_id.clone(), a.request_id.clone()))
        });
        let question = snapshot.questions.first();
        match &self.prompt {
            Some(Prompt::Exit(_))
            | Some(Prompt::Sessions(_))
            | Some(Prompt::Models(_))
            | Some(Prompt::Providers(_))
            | Some(Prompt::Plugins(_))
            | Some(Prompt::Runtime(_))
            | Some(Prompt::Management(_))
            | Some(Prompt::Login(_))
            | Some(Prompt::Approvals(_))
            | Some(Prompt::Theme(_))
            | Some(Prompt::Language(_))
            | Some(Prompt::Env(_))
            | Some(Prompt::RemoteAccess(_))
            | Some(Prompt::Devices(_))
            | Some(Prompt::Settings(_))
            | Some(Prompt::AutoReview(_))
            | Some(Prompt::Lines(_))
            | Some(Prompt::Timeline(_))
            | Some(Prompt::Queue(_))
            | Some(Prompt::Export(_))
            | Some(Prompt::Report(_))
            | Some(Prompt::Fork(_)) => {}
            Some(Prompt::Tasks(_)) if approval.is_none() && question.is_none() => {}
            Some(Prompt::Upgrade(_)) if approval.is_none() && question.is_none() => {}
            Some(Prompt::Permission(p))
                if approval.is_some_and(|a| {
                    a.request_id == p.request_id && a.branch_id == p.branch_id
                }) => {}
            Some(Prompt::Ask(p)) if question.is_some_and(|q| q == &p.call) => {}
            _ => {
                if let Some(Prompt::Upgrade(dialog)) = self.prompt.take() {
                    self.upgrade = Some(dialog);
                }
                self.prompt = if let Some(a) = approval {
                    let mut prompt = PermissionPrompt::new(
                        a.request_id.clone(),
                        a.branch_id.clone(),
                        a.reason.clone(),
                        a.tool_name.clone(),
                        a.tool_input.clone(),
                        a.always.is_some(),
                    )
                    .with_env(
                        a.env.clone(),
                        self.environments_supported || self.session_envs.is_some(),
                    )
                    .with_grant(a.grant.clone());
                    prompt.set_member(a.member.clone());
                    Some(Prompt::Permission(prompt))
                } else {
                    question.map(|q| {
                        let held = self.question_stash.take().filter(|held| held.call == *q);
                        Prompt::Ask(held.unwrap_or_else(|| AskUserPrompt::new(q.clone())))
                    })
                };
            }
        }
        if let Some(Prompt::Permission(prompt)) = &mut self.prompt
            && let Some(approval) = approval
        {
            prompt.set_member(approval.member.clone());
        }
        self.reopen_upgrade();
    }

    pub(super) fn queued(&self) -> Vec<String> {
        self.snapshot
            .as_ref()
            .map(|snapshot| {
                snapshot
                    .queued
                    .iter()
                    .filter(|input| input.held)
                    .map(|input| input.id.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(super) fn upload_scope(&self, session: &str, line: &str) -> (String, String, String) {
        (
            self.target
                .as_ref()
                .map(|t| t.id.clone())
                .unwrap_or_default(),
            session.into(),
            line.into(),
        )
    }

    pub(super) fn retain_upload(&mut self, session: String, line: String, parts: Vec<DraftPart>) {
        self.retained_uploads
            .insert(self.upload_scope(&session, &line), parts);
    }

    pub(super) fn restore_retained_upload(&mut self) {
        if self.retained_uploads.is_empty() {
            return;
        }
        let key = self.upload_scope(&self.session_id, &self.target_line());
        if let Some(parts) = self.retained_uploads.remove(&key) {
            self.leave_send_now_composer();
            self.composer.restore_draft(parts);
        }
    }

    pub(super) fn switch_would_strand_drafts(&self) -> bool {
        let drafts = usize::from(self.has_stashed_draft())
            + usize::from(self.has_detached_send_now_draft())
            + self.unsent_send_now.len()
            + usize::from(self.has_active_draft() || self.preparing_draft.is_some());
        drafts > 1
    }

    pub(super) fn retain_preparing_draft(&mut self) {
        if let Some(pending) = self.preparing_draft.take() {
            pending.cancel.cancel();
            if let Origin::Session(sid) = pending.session
                && (sid != self.session_id || pending.line != self.target_line())
            {
                self.retain_upload(sid, pending.line, pending.original);
            } else {
                self.leave_send_now_composer();
                self.composer.restore_draft(pending.original);
            }
        }
    }

    pub(super) fn branch_command_active(&self) -> bool {
        self.composer.command_entry()
            && !self.composer.slash_palette_open()
            && is_branch_command_text(self.composer.text())
    }

    pub(super) fn opening_line(&self) -> bool {
        self.line_draft.is_some() || self.branch_command_active()
    }

    pub(super) fn branch_create_title_supported(&self) -> bool {
        self.snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.branch_create_title)
    }

    pub(super) fn line_title_visible(&self) -> bool {
        self.opening_line() && self.branch_create_title_supported()
    }

    pub(super) fn line_title_focused(&self) -> bool {
        self.line_title_visible() && self.line_title.focus == LineField::Title
    }

    pub(super) fn focus_line_task(&mut self) {
        self.line_title.focus = LineField::Task;
    }

    pub(super) fn cancel_line_entry(&mut self) -> bool {
        if self.line_draft.take().is_some() || self.branch_command_active() {
            self.line_title.clear();
            self.composer.clear();
            true
        } else {
            false
        }
    }

    pub(super) fn sync_line_title(&mut self) {
        if !self.opening_line() {
            self.line_title.clear();
        } else if self.snapshot.is_some() && !self.branch_create_title_supported() {
            self.line_title.focus = LineField::Task;
        }
    }

    pub(super) fn validated_line_title(&self) -> Result<Option<String>, String> {
        if !self.branch_create_title_supported() {
            return Ok(None);
        }
        validate_branch_title(self.line_title.text())
    }

    pub(super) fn cut_message_count(&self, at: u64) -> Option<usize> {
        let snapshot = self.snapshot.as_ref()?;
        if !snapshot.history_complete {
            return None;
        }
        let inherited = if snapshot.focus == ROOT_BRANCH_ID {
            0
        } else {
            snapshot
                .lines
                .iter()
                .find(|line| line.id == snapshot.focus)?
                .cut?
                .messages
        };
        let own = snapshot
            .rows
            .iter()
            .filter(|row| {
                row.line.is_none()
                    && row.branch_id.is_none()
                    && row.kind == RowKind::UserMessage
                    && row.cut.is_some_and(|cut| cut < at)
            })
            .count();
        let total = inherited + own;
        (total > 0).then_some(total)
    }

    pub(super) fn line_box_title(&self) -> Option<String> {
        if !self.line_title_visible() {
            return None;
        }
        let snapshot = self.snapshot.as_ref()?;
        let (parent, message_number) = match &self.line_draft {
            Some(draft) => (draft.parent.as_str(), draft.message_number),
            None => (
                snapshot.focus.as_str(),
                snapshot
                    .ended
                    .and_then(|(sequence, _)| self.cut_message_count(sequence)),
            ),
        };
        let base = tf(
            "⑂ new line from {id}",
            &[("id", &line_name(&snapshot.lines, parent))],
        );
        Some(match message_number {
            Some(count) => format!(
                "{base} · {}",
                tf("after message {count}", &[("count", &count.to_string())])
            ),
            None => base,
        })
    }

    pub(super) fn workspace_place(&self, cells: usize) -> String {
        if self.line_title_visible() {
            return t("Tab switch field · Enter open · Esc cancel").to_owned();
        }
        if let Some(draft) = &self.line_draft {
            let lines = self.snapshot.as_ref().map_or(&[][..], |s| &s.lines[..]);
            return tf(
                "⑂ new line from {id} · Esc cancel",
                &[("id", &line_name(lines, &draft.parent))],
            );
        }
        let branch = self.branch.as_deref();
        let Some(snapshot) = self
            .snapshot
            .as_ref()
            .filter(|s| !s.focus.is_empty() && s.focus != ROOT_BRANCH_ID)
        else {
            return workspace_label(&self.workspace, branch, cells);
        };
        let line = format!("⑂ {}", line_path(&snapshot.lines, &snapshot.focus));
        let whole = format!("{} · {line}", whole_workspace(&self.workspace, branch));
        if width_of(&whole) <= cells {
            return whole;
        }
        if width_of(&line) <= cells {
            return line;
        }
        whole
    }

    pub(super) fn open_line(&mut self, text: &str, title: Option<String>) {
        let Some(draft) = self.line_draft.take() else {
            return;
        };
        self.line_title.clear();
        let text = text.trim().to_owned();
        history::append(&self.home, &self.history_key, &text);
        self.composer.push_history(&text);
        self.host.send(Command::OpenLine {
            session_id: draft.session_id,
            projection_id: draft.projection_id,
            parent: draft.parent,
            at: draft.at,
            prompt: text,
            title,
        });
    }

    pub(super) fn open_branch_command(&mut self, args: &str, title: Option<String>) -> Outcome {
        match self.head_cut().and_then(|at| self.line_at(None, at)) {
            Some(draft) => {
                self.line_draft = Some(draft);
                self.open_line(args, title);
            }
            None => self.composer.set_command_draft(&format!("/branch {args}")),
        }
        Outcome::Continue
    }

    pub(super) fn draft_line(&mut self, branch: Option<&str>, at: u64, text: &str) {
        if let Some(draft) = self.line_at(branch, at) {
            self.detach_send_now_for_overlay();
            self.line_title.clear();
            self.line_draft = Some(draft);
            self.dismiss_suggestion();
            self.composer.set_draft(text);
        }
    }

    pub(super) fn line_at(&mut self, branch: Option<&str>, at: u64) -> Option<LineDraft> {
        let Some(snapshot) = &self.snapshot else {
            self.set_notice(t("No active session"));
            return None;
        };
        if let Some(line) = snapshot.lines.iter().find(|line| line.id == snapshot.focus)
            && !matches!(
                line.state,
                LineState::Main | LineState::Working | LineState::Waiting
            )
        {
            self.set_notice(format!("{} {}", t("Line has ended:"), line.id));
            return None;
        }
        let session_id = snapshot.session_id.clone();
        let projection_id = snapshot.projection_id;
        let parent = branch.unwrap_or(&snapshot.focus).to_owned();
        let message_number = (parent == snapshot.focus)
            .then(|| self.cut_message_count(at))
            .flatten();
        Some(LineDraft {
            session_id,
            projection_id,
            parent,
            at,
            message_number,
        })
    }

    pub(super) fn ask_fork(
        &mut self,
        branch: Option<&str>,
        at: u64,
        text: String,
        before: Option<String>,
    ) {
        let Some(snapshot) = &self.snapshot else {
            self.set_notice(t("No active session"));
            return;
        };
        if branch.unwrap_or(&snapshot.focus) != ROOT_BRANCH_ID {
            self.set_notice(t("A fork copies main; b opens a line here"));
            return;
        }
        let timeline = match self.prompt.take() {
            Some(Prompt::Timeline(panel)) => Some(panel),
            prompt => {
                self.prompt = prompt;
                None
            }
        };
        self.open_prompt(Prompt::Fork(ForkAsk {
            at,
            text,
            before,
            create: false,
            timeline,
        }));
    }

    pub(super) fn fork(&mut self, at: u64, text: String) {
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        self.host.send(Command::Fork {
            session_id: snapshot.session_id.clone(),
            projection_id: snapshot.projection_id,
            at,
        });
        self.switches.begin(SwitchKind::Forked);
        self.fork_draft = Some(text);
    }

    pub(super) fn head_cut(&mut self) -> Option<u64> {
        let cut = self.snapshot.as_ref()?.ended.map(|(sequence, _)| sequence);
        if cut.is_none() {
            self.set_notice(t("No finished turn to cut at yet"));
        }
        cut
    }

    pub(super) fn kept_draft(
        &mut self,
        area: &Area,
        target: &WriteTarget,
    ) -> Option<(WriteTarget, editor::Draft, Option<serde_json::Value>)> {
        let at = self
            .management_edits
            .iter()
            .position(|kept| kept.area == *area && kept.target.same_target(target))?;
        let kept = self.management_edits.remove(at);
        if kept.draft.text().is_err() {
            self.management_edits.push(kept);
            return None;
        }
        Some((kept.target, kept.draft, kept.seed))
    }

    pub(super) fn remember_named(&mut self, request: &ManagementRequest) {
        let Some(Prompt::Management(panel)) = &self.prompt else {
            return;
        };
        self.management_named = Some((
            request.area.clone(),
            request.action.clone(),
            panel.label_of(&request.action),
        ));
    }

    pub(super) fn take_named(&mut self, request: &ManagementRequest) -> Option<String> {
        let same = self
            .management_named
            .as_ref()
            .is_some_and(|(area, action, _)| *area == request.area && *action == request.action);
        if same {
            self.management_named.take().and_then(|(_, _, name)| name)
        } else {
            None
        }
    }

    pub(super) fn take_draft(&mut self, request: &ManagementRequest) -> Option<ManagementDraft> {
        let at = self.management_edits.iter().position(|kept| {
            kept.area == request.area && kept.target.is_written_by(&request.action)
        })?;
        Some(self.management_edits.remove(at))
    }

    pub(super) fn hold_draft(&mut self, kept: ManagementDraft) {
        while let Some(at) = self
            .management_edits
            .iter()
            .position(|held| held.area == kept.area && held.target.same_target(&kept.target))
        {
            self.management_edits.remove(at).draft.remove();
        }
        self.management_edits.push(kept);
    }

    pub(super) fn failed(&mut self, message: String) {
        if let Some(Prompt::Management(panel)) = &mut self.prompt {
            panel.failed(message);
        } else {
            self.set_notice(message);
        }
    }

    pub(super) fn keep_draft(
        &mut self,
        area: Area,
        target: WriteTarget,
        draft: editor::Draft,
        seed: Option<serde_json::Value>,
        message: String,
    ) {
        self.failed(message);
        self.hold_draft(ManagementDraft {
            area,
            target,
            draft,
            seed,
        });
    }

    pub(super) fn write_draft(
        &mut self,
        kept: ManagementDraft,
        reopened: bool,
        program: String,
        result: std::io::Result<std::process::ExitStatus>,
    ) {
        let ManagementDraft {
            area,
            target,
            draft,
            seed,
        } = kept;
        let path = draft.path().display().to_string();
        let read = match result {
            Ok(status) if status.success() => draft.text(),
            Ok(status) => {
                self.keep_draft(
                    area,
                    target,
                    draft,
                    seed,
                    format!(
                        "{} Nothing was written. Your text is kept in {path}.",
                        editor::exited(status)
                    ),
                );
                return;
            }
            Err(error) => {
                let message = format!("{program}: {error}");
                if reopened {
                    self.keep_draft(
                        area,
                        target,
                        draft,
                        seed,
                        format!("{message} Your text is kept in {path}."),
                    );
                } else {
                    self.failed(message);
                    draft.remove();
                }
                return;
            }
        };
        enum Next {
            Keep,
            Unchanged,
            Write(serde_json::Value),
        }
        let next = {
            let Some(Prompt::Management(panel)) = &mut self.prompt else {
                return;
            };
            match read.and_then(|text| {
                serde_json::from_str::<serde_json::Value>(&text)
                    .map_err(|error| format!("{path}: {error}"))
            }) {
                Err(error) => {
                    panel.failed(error);
                    panel.kept(&area, &path);
                    Next::Keep
                }
                Ok(document) if panel.document(&target) == Some(&document) => {
                    panel.unchanged();
                    Next::Unchanged
                }
                Ok(document) => Next::Write(document),
            }
        };
        match next {
            Next::Keep => self.hold_draft(ManagementDraft {
                area,
                target,
                draft,
                seed,
            }),
            Next::Unchanged => {
                draft.remove();
            }
            Next::Write(document) => {
                if let Some(Prompt::Management(panel)) = &mut self.prompt {
                    panel.saving();
                }
                let action = match &target {
                    WriteTarget::Create => ManagementAction::Add { document },
                    WriteTarget::Area { revision } => ManagementAction::Save {
                        id: None,
                        source: None,
                        expected_revision: revision.clone(),
                        document,
                    },
                    WriteTarget::Entry {
                        id,
                        source,
                        revision,
                    } => ManagementAction::Save {
                        id: Some(id.clone()),
                        source: source.clone(),
                        expected_revision: revision.clone(),
                        document,
                    },
                    WriteTarget::Run { id, source } => ManagementAction::Run {
                        id: id.clone(),
                        source: source.clone(),
                        document: Some(document),
                        seed: seed.clone(),
                    },
                };
                self.hold_draft(ManagementDraft {
                    area: area.clone(),
                    target,
                    draft,
                    seed,
                });
                let request = ManagementRequest { area, action };
                self.remember_named(&request);
                self.host.send(Command::Management(request));
            }
        }
    }
}
