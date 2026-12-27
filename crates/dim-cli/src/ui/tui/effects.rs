use super::*;

impl App {
    pub(super) fn apply_effect(&mut self, effect: Effect) -> Outcome {
        match effect {
            Effect::None => {}
            Effect::UseSkill(name) => {
                self.prompt = None;
                self.composer.prepend_skill(&format!("/skill:{name}"));
            }
            Effect::Close => {
                if matches!(self.prompt, Some(Prompt::Sessions(_))) {
                    self.host.send(Command::CloseSessions);
                }
                if matches!(self.prompt, Some(Prompt::Management(_)))
                    && let Some(mut panel) = self.models_return.take()
                {
                    let effect = panel.refresh();
                    self.prompt = Some(Prompt::Models(Box::new(panel)));
                    self.apply_effect(effect);
                    return Outcome::Continue;
                }
                self.prompt = match self.prompt.take() {
                    Some(Prompt::Fork(ask)) => ask.timeline.map(Prompt::Timeline),
                    _ => None,
                };
            }
            Effect::Fork => {
                if let Some(Prompt::Fork(ask)) = self.prompt.take() {
                    self.fork(ask.at, ask.text);
                }
            }
            Effect::Exit => return Outcome::Exit(130),
            Effect::UpgradeNow => {
                if self.update_blocked().is_some() {
                    if let Some(Prompt::Upgrade(dialog)) = &mut self.prompt {
                        dialog.block();
                    }
                } else {
                    self.prompt = None;
                    self.update_requested = true;
                    return Outcome::Exit(0);
                }
            }
            Effect::UpgradeSkip(version) => {
                self.prompt = None;
                match crate::commands::update::skip(&self.home, &version) {
                    Ok(()) => self.set_notice(tf("Skipped {version}.", &[("version", &version)])),
                    Err(error) => self.notices.push(error.to_string()),
                }
            }
            Effect::RetryApproval {
                request_id,
                branch_id,
            } => {
                self.answered
                    .remove(&(branch_id.clone(), request_id.clone()));
                self.host.send(Command::RetryApproval {
                    request_id,
                    branch_id,
                });
            }
            Effect::Approval {
                request_id,
                branch_id,
                allow,
                remember,
                grant,
            } => {
                self.answered
                    .insert((branch_id.clone(), request_id.clone()));
                self.host.send(Command::Approval {
                    request_id,
                    branch_id,
                    allow,
                    remember,
                    grant,
                });
                self.prompt = None;
                self.sync_prompt();
            }
            Effect::Answers { call, answers } => {
                if let Some(Prompt::Ask(prompt)) = &mut self.prompt {
                    prompt.sending = true;
                    prompt.error = None;
                }
                self.host.send(Command::AskAnswers {
                    session_id: self.session_id.clone(),
                    call,
                    answers,
                });
            }
            Effect::Cancel { call } => {
                if let Some(Prompt::Ask(prompt)) = &mut self.prompt {
                    prompt.sending = true;
                    prompt.error = None;
                }
                self.host.send(Command::AskCancel {
                    session_id: self.session_id.clone(),
                    call,
                });
            }
            Effect::Notice(text) => self.set_notice(text),
            Effect::InputControl { input_id, action } => {
                self.host.send(Command::InputControl { input_id, action });
            }
            Effect::Export(format) => {
                self.prompt = None;
                self.host.send(Command::Export(format));
            }
            Effect::FocusLine(line) => {
                self.prompt = None;
                if let Some(snapshot) = &self.snapshot
                    && let Some(failed) = snapshot.lines.iter().find(|item| {
                        item.id == line && item.state == LineState::CreationInterrupted
                    })
                    && let (Some(parent), Some(at)) = (&failed.parent, failed.branch_point)
                {
                    if parent != &snapshot.focus {
                        self.set_notice(format!(
                            "Open parent {parent} in /lines first, then retry {line}"
                        ));
                    } else if self.has_active_draft() || self.has_stashed_draft() {
                        self.set_notice("Finish the current draft before retrying the branch");
                    } else {
                        let title = failed.title.clone();
                        self.draft_line(None, at, "");
                        if self.line_draft.is_some() {
                            if let Some(title) = title
                                && self.branch_create_title_supported()
                            {
                                self.line_title.paste(&title);
                            }
                            self.set_notice(format!(
                                "Retry {line}: enter the task or press Up for history"
                            ));
                        }
                    }
                } else {
                    self.host.send(Command::FocusLine(line));
                }
            }
            Effect::Timeline { row_id, action } => {
                if action != TimelineAction::Fork {
                    self.prompt = None;
                }
                self.timeline(&row_id, action);
            }
            Effect::EndLine {
                session_id,
                projection_id,
                branch_id,
            } => {
                self.host.send(Command::EndLine {
                    session_id,
                    projection_id,
                    branch_id,
                });
            }
            Effect::SetDefaultLine {
                session_id,
                projection_id,
                branch_id,
            } => {
                self.host.send(Command::SetDefaultLine {
                    session_id,
                    projection_id,
                    branch_id,
                });
            }
            Effect::Resume(id) => {
                self.switches.begin(SwitchKind::Resumed);
                self.host.send(Command::CloseSessions);
                self.prompt = None;
                self.leave_send_now_composer();
                self.composer.clear();
                self.host.send(Command::Resume(id));
            }
            Effect::DeleteSession { session_id, name } => {
                if session_id == self.session_id {
                    self.switches.begin_delete(&session_id);
                }
                self.host.send(Command::DeleteSession { session_id, name });
            }
            Effect::Refresh => match &mut self.prompt {
                Some(Prompt::Providers(_)) => self.host.send(Command::ListProviders),
                Some(Prompt::Plugins(_)) => self.host.send(Command::ListPlugins),
                Some(Prompt::Sessions(panel)) => {
                    panel.refresh();
                    self.sync_sessions();
                }
                _ => {}
            },
            Effect::OpenPermissions => {
                let panel = self.permissions_panel();
                self.open_prompt(Prompt::Approvals(panel));
            }
            Effect::OpenArea { area, note } => {
                let taken = self.prompt.take();
                self.permissions_return = None;
                self.models_return = None;
                match taken {
                    Some(Prompt::Approvals(panel)) => self.permissions_return = Some(panel),
                    Some(Prompt::Models(panel)) => self.models_return = Some(*panel),
                    prompt => self.prompt = prompt,
                }
                self.open_management(area, note);
            }
            Effect::StopTask {
                session_id,
                projection_id,
                target,
            } => self.host.send(Command::StopTask {
                session_id,
                projection_id,
                target,
            }),
            Effect::StopMember {
                session_id,
                projection_id,
                member_id,
            } => self.host.send(Command::StopMember {
                session_id,
                projection_id,
                member_id,
            }),
            Effect::StopTasks {
                session_id,
                projection_id,
            } => self.host.send(Command::StopTasks {
                session_id,
                projection_id,
            }),
            Effect::WorkflowControl {
                session_id,
                projection_id,
                run_id,
                action,
            } => self.host.send(Command::WorkflowControl {
                session_id,
                projection_id,
                run_id,
                action,
            }),
            Effect::LanguagePreview(locale) => {
                i18n::set(locale.unwrap_or_else(i18n::system_locale));
            }
            Effect::LanguageRestore(locale) => {
                self.prompt = None;
                i18n::set(locale.unwrap_or_else(i18n::system_locale));
            }
            Effect::LanguageApply(locale) => {
                self.prompt = None;
                let active = locale.unwrap_or_else(i18n::system_locale);
                i18n::set(active);
                self.host.send(Command::SetLocale(active.code()));
                let saved = match locale {
                    Some(locale) => {
                        crate::ui::config::write(&self.home, i18n::LOCALE_KEY, locale.code().into())
                    }
                    None => crate::ui::config::remove(&self.home, i18n::LOCALE_KEY),
                };
                self.set_notice(match (saved, locale) {
                    (Some(error), _) => {
                        tf("Could not save the language: {error}", &[("error", &error)])
                    }
                    (None, Some(locale)) => {
                        tf("Language set to {locale}", &[("locale", locale.label())])
                    }
                    (None, None) => t("Language set to system default").to_owned(),
                });
            }
            Effect::EnvRefresh => {
                self.host.send(Command::ListEnvironments);
            }
            Effect::EnvSetDefault(target) => {
                self.host.send(Command::EnvSetDefault { target });
            }
            Effect::EnvAttach(target) => {
                self.host.send(Command::EnvAttach {
                    target,
                    make_default: true,
                });
            }
            Effect::EnvConnectE2b => {
                self.host
                    .send(Command::EnvConnectE2b { make_default: true });
            }
            Effect::EnvDetach(target) => {
                self.host.send(Command::EnvDetach { target });
            }
            Effect::Setting(setting) => {
                let from_permissions = setting == Setting::AutoReview
                    && matches!(self.prompt, Some(Prompt::Approvals(_)));
                if from_permissions && let Some(Prompt::Approvals(panel)) = self.prompt.take() {
                    self.permissions_return = Some(panel);
                }
                let settings_return = self.settings_return;
                self.setting(setting);
                if from_permissions {
                    self.settings_return = settings_return;
                }
            }
            Effect::EditPrompt(field) => {
                if self.pending_prompt.is_some() {
                    self.set_notice(t("A prompt save is still in progress"));
                    return Outcome::Continue;
                }
                let Some(setting) = &self.prompt_setting else {
                    self.set_notice(t("Prompt settings are not available"));
                    return Outcome::Continue;
                };
                let text = setting.text(field).unwrap_or_default().to_owned();
                let revision = setting.revision.clone();
                return Outcome::EditPrompt {
                    field,
                    text,
                    revision,
                };
            }
            Effect::ResetPrompt(field) => {
                if self.pending_prompt.is_some() {
                    self.set_notice(t("A prompt save is still in progress"));
                    return Outcome::Continue;
                }
                let Some(setting) = &self.prompt_setting else {
                    self.set_notice(t("Prompt settings are not available"));
                    return Outcome::Continue;
                };
                let revision = setting.revision.clone();
                let old = setting.text(field).map(str::to_owned);
                if let Some(text) = old {
                    match editor::Draft::open_text(&self.home, field.key(), "md", &text) {
                        Ok(draft) => {
                            let path = draft.path().display().to_string();
                            self.set_notice(tf(
                                "Resetting {field}; the old text is kept in {path}",
                                &[("field", field.key()), ("path", &path)],
                            ));
                        }
                        Err(error) => {
                            self.set_notice(error);
                            return Outcome::Continue;
                        }
                    }
                }
                let request = self.next_prompt_request;
                self.next_prompt_request = self.next_prompt_request.wrapping_add(1);
                self.pending_prompt = Some(PendingPrompt {
                    request,
                    field,
                    draft: None,
                });
                self.host.send(Command::ResetPromptSetting {
                    field,
                    revision,
                    request,
                });
            }
            Effect::SaveCompaction(text) => {
                let Some(model) = self
                    .compaction_adopted
                    .as_ref()
                    .map(|adopted| (adopted.provider_id.clone(), adopted.model_id.clone()))
                else {
                    self.set_notice(t("Compaction settings are not available"));
                    return Outcome::Continue;
                };
                let Some(setting) = self.compaction_setting.clone() else {
                    self.set_notice(t("Compaction settings are not available"));
                    return Outcome::Continue;
                };
                let trimmed = text.trim();
                let exact = format!("{}/{}", model.0, model.1);
                let entry = if trimmed.is_empty() {
                    if !setting.document.models.contains_key(&exact) {
                        return Outcome::Continue;
                    }
                    None
                } else {
                    match dim_agent_types::compaction_settings::CompactionWindowSpec::parse(trimmed)
                    {
                        Ok(spec) => Some(spec),
                        Err(error) => {
                            self.set_notice(error.to_string());
                            return Outcome::Continue;
                        }
                    }
                };
                let mut document = setting.document;
                match entry {
                    Some(spec) => {
                        document.models.insert(exact, spec);
                    }
                    None => {
                        document.models.remove(&exact);
                    }
                }
                self.host.send(Command::SaveCompactionSetting {
                    expected_revision: setting.revision,
                    document,
                    provider_id: model.0,
                    model_id: model.1,
                    entry,
                });
            }
            Effect::ResetCompaction => {
                let Some(model) = self
                    .compaction_adopted
                    .as_ref()
                    .map(|adopted| (adopted.provider_id.clone(), adopted.model_id.clone()))
                else {
                    return Outcome::Continue;
                };
                let Some(setting) = self.compaction_setting.clone() else {
                    return Outcome::Continue;
                };
                let exact = format!("{}/{}", model.0, model.1);
                if !setting.document.models.contains_key(&exact) {
                    return Outcome::Continue;
                }
                let mut document = setting.document;
                document.models.remove(&exact);
                self.host.send(Command::SaveCompactionSetting {
                    expected_revision: setting.revision,
                    document,
                    provider_id: model.0,
                    model_id: model.1,
                    entry: None,
                });
            }
            Effect::ThemePreview(id) => self.paint_theme(&id),
            Effect::ThemeRestore(id) => {
                self.prompt = None;
                self.paint_theme(&id);
            }
            Effect::ThemeApply(id) => {
                self.prompt = None;
                self.paint_theme(&id);
                if let Some(error) = crate::ui::theme_panel::save_theme_id(&self.home, &id) {
                    self.set_notice(error);
                }
            }
            Effect::SetPermission(preset) => {
                self.prompt = None;
                self.host.send(
                    self.permission_change(crate::args::permission::PresetSelection::Preset(
                        preset,
                    )),
                );
            }
            Effect::Provider(action) => self.host.send(Command::Provider(action)),
            Effect::Plugin(action) => self.host.send(Command::Plugin(action)),
            Effect::Runtime(action) => self.host.send(Command::Runtime(action)),
            Effect::OpenRuntime(name) => {
                self.open_prompt(Prompt::Runtime(RuntimePanel::on(&name)));
                self.host.send(Command::ListRuntimes);
            }
            Effect::Management(request) => {
                self.remember_named(&request);
                self.host.send(Command::Management(request));
            }
            Effect::EditManagement {
                area,
                target,
                text,
                seed,
            } => {
                return Outcome::Edit {
                    area,
                    target,
                    text,
                    seed,
                };
            }
            Effect::RemoteAccessLogin => {
                self.remote_login_return = true;
                self.run_command("login", "");
            }
            Effect::OauthStart(start) => self.host.send(Command::OauthStart(start)),
            Effect::OauthCancel => self.host.send(Command::OauthCancel),
            Effect::OauthBack => {}
            Effect::OauthPaste(url) => self.host.send(Command::OauthPaste(url)),
            Effect::RefreshAccountModels {
                provider_id,
                attempt,
            } => self.host.send(Command::RefreshAccountModels {
                provider_id,
                attempt,
            }),
            Effect::Connected(provider_id) => {
                self.set_notice(tf("Connected {provider}", &[("provider", &provider_id)]));
                if provider_id == DIM_OAUTH_ID {
                    self.signed_in = true;
                    self.host.send(Command::LoginStatus(provider_id.clone()));
                }
                if std::mem::take(&mut self.remote_login_return) {
                    self.open_prompt(Prompt::RemoteAccess(Box::new(
                        super::remote_access::RemoteAccess::after_login(self.home.clone()),
                    )));
                } else {
                    let mut models = ModelsPanel::new();
                    if provider_id == crate::commands::login::CHATGPT_PROVIDER_ID {
                        let effect = models.paste("OpenAI ChatGPT");
                        self.prompt = Some(Prompt::Models(Box::new(models)));
                        self.apply_effect(effect);
                    } else {
                        self.prompt = Some(Prompt::Models(Box::new(models)));
                        self.host.send(Command::ListModels);
                    }
                }
            }
            Effect::OpenModels => {
                self.prompt = Some(Prompt::Models(Box::new(ModelsPanel::new())));
                self.host.send(Command::ListModels);
            }
            Effect::Logout(target) => self.host.send(Command::Logout(target)),
            Effect::LoginStatus(provider_id) => self.host.send(Command::LoginStatus(provider_id)),
            Effect::ChatGptProfiles => self.host.send(Command::ChatGptProfiles),
            Effect::SelectChatGptProfile {
                profile_id,
                attempt,
            } => self.host.send(Command::SelectChatGptProfile {
                profile_id,
                attempt,
            }),
            Effect::LoginUsage(provider_id) => self.host.send(Command::LoginUsage(provider_id)),
            Effect::OpenUrl(url) => {
                let opened = crate::commands::browser::open(&url);
                self.set_notice(if opened {
                    t("Opened link")
                } else {
                    t("The browser could not be opened. Open the link manually, then return here.")
                });
            }
            Effect::QueryModels { query, after } => {
                self.host.send(Command::QueryModels { query, after })
            }
            Effect::ClearModelPreferences {
                query,
                batches,
                provider_id,
                model_id,
                expected_version,
            } => {
                self.host.send(Command::ClearModelPreferences {
                    query,
                    batches,
                    provider_id,
                    model_id,
                    expected_version,
                });
            }
            Effect::SelectModel {
                provider_id,
                model_id,
                reasoning_effort,
                label,
            } => {
                self.prompt = None;
                self.host.send(Command::SelectModel {
                    provider_id,
                    model_id,
                    reasoning_effort,
                    label,
                });
            }
            Effect::SetEffort { model, value } => {
                self.prompt = None;
                if self
                    .label
                    .as_ref()
                    .is_some_and(|label| label.model == model)
                {
                    self.host.send(Command::Configure {
                        text: format!("/effort {value}"),
                        line: self.target_line(),
                        session: self.target_session(),
                    });
                } else {
                    self.set_notice(t(
                        "Model changed; reopen /effort to choose its reasoning effort.",
                    ));
                }
            }
            Effect::SaveIsolation {
                expected_revision,
                sandbox,
                network,
            } => self.host.send(Command::SaveIsolation {
                expected_revision,
                sandbox,
                network,
            }),
            Effect::ReadModelPolicy => self.host.send(Command::ReadModelPolicy),
            Effect::ReadAutoReview => self.host.send(Command::ReadAutoReview),
            Effect::SaveAutoReview {
                expected_revision,
                model,
                decision_model,
            } => self.host.send(Command::SaveAutoReview {
                expected_revision,
                model,
                decision_model,
            }),
            Effect::SetModelPolicy {
                expected_revision,
                policy,
            } => self.host.send(Command::SetModelPolicy {
                expected_revision,
                policy,
            }),
        }
        if self.prompt.is_none()
            && let Some(mut panel) = self.permissions_return.take()
        {
            panel.set_policy(self.permission_policy.as_ref());
            self.open_prompt(Prompt::Approvals(panel));
        }
        if self.prompt.is_none() && std::mem::take(&mut self.remote_login_return) {
            self.open_prompt(Prompt::RemoteAccess(Box::new(
                super::remote_access::RemoteAccess::account_details(self.home.clone()),
            )));
        }
        if self.prompt.is_none()
            && let Some(setting) = self.settings_return.take()
        {
            self.open_settings(setting);
        }
        if self.prompt.is_none() {
            self.sync_prompt();
            self.reopen_upgrade();
        }
        Outcome::Continue
    }

    pub(super) fn sync_task_details(&mut self) {
        let target = match &self.prompt {
            Some(Prompt::Tasks(panel)) => panel
                .output_target()
                .map(|target| (panel.projection_id, target.clone())),
            _ => None,
        };
        if target != self.output_target {
            let projection_id = target
                .as_ref()
                .or(self.output_target.as_ref())
                .expect("changed output watch")
                .0;
            self.host.send(Command::WatchTaskOutput {
                projection_id,
                target: target.as_ref().map(|(_, target)| target.clone()),
            });
            self.output_target = target;
        }
        let member = match &self.prompt {
            Some(Prompt::Tasks(panel)) => panel
                .member_target()
                .map(|(id, target)| (panel.projection_id, id.to_owned(), target)),
            _ => None,
        };
        if member != self.member_target {
            self.member_history.clear();
            self.member_choices.clear();
            self.member_expansions.clear();
            let projection_id = member
                .as_ref()
                .or(self.member_target.as_ref())
                .expect("changed member view")
                .0;
            self.host.send(Command::WatchMember {
                projection_id,
                member: member
                    .as_ref()
                    .map(|(_, id, task)| (id.clone(), task.clone())),
            });
            self.member_target = member;
        }
    }

    pub(super) fn sync_compaction_details(&mut self) {
        use crate::model::view::CompactionTarget;
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        let mut targets = std::collections::BTreeSet::new();
        if !self.awaiting_window && snapshot.history_complete {
            for block in &self.history {
                if let Block::Compaction {
                    expanded: true,
                    target: Some(target),
                    ..
                } = block
                {
                    targets.insert(target.clone());
                }
            }
            if self.tool_detail == Detail::Expanded
                && let Some(side) = &snapshot.side
            {
                for row in &side.rows {
                    if let Some(detail) = row
                        .compaction
                        .as_ref()
                        .and_then(|view| view.detail.as_ref())
                    {
                        targets.insert(CompactionTarget {
                            session_id: snapshot.session_id.clone(),
                            branch_id: side.id.clone(),
                            event_id: detail.event_id.clone(),
                            sequence: detail.sequence,
                            inherited: false,
                        });
                    }
                }
            }
            if let Some(Prompt::Tasks(panel)) = &self.prompt {
                targets.extend(panel.compaction_targets());
            }
        }
        if targets.is_empty() && self.compaction_targets.is_none() {
            return;
        }
        let next = (snapshot.projection_id, targets);
        if self.compaction_targets.as_ref() != Some(&next) {
            self.host.send(Command::CompactionDetails {
                projection_id: next.0,
                targets: next.1.clone(),
            });
            self.compaction_targets = (!next.1.is_empty()).then_some(next);
        }
    }

    pub(super) fn sync_tool_origins(&self) {
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        for (index, row) in snapshot.rows.iter().enumerate() {
            if row.kind != RowKind::ToolCall || !opens_group(&snapshot.rows, index) {
                continue;
            }
            let rows = group_rows(&snapshot.rows, index);
            if rows.iter().all(|call| {
                call.pending
                    || call.tool_lookup_done
                    || call.tool_name.is_some() && call.tool_input.is_some()
            }) {
                continue;
            }
            let group = self.fullscreen.then(|| {
                project_fullscreen_group(
                    &rows,
                    self.shown_tool_detail(),
                    self.tool_choices.get(&self.tool_scope()),
                )
            });
            if group.is_none() && self.shown_tool_detail() != Detail::Expanded {
                continue;
            }
            let single_root = rows
                .iter()
                .filter(|call| call.parent_call_id.is_none())
                .count()
                == 1;
            for call in rows {
                if call.pending
                    || call.tool_lookup_done
                    || call.tool_name.is_some() && call.tool_input.is_some()
                {
                    continue;
                }
                if let Some(group) = &group {
                    let node = if single_root
                        && call.parent_call_id.is_none()
                        && call.tool_name.as_deref() == Some("run_js")
                    {
                        group.id.clone()
                    } else {
                        format!("call:{}", call.row_id)
                    };
                    if !group.is_open(&node) {
                        continue;
                    }
                }
                if let (Some(request_id), Some(call_id)) = (&call.batch, &call.call_id) {
                    self.host.send(Command::ToolOrigin {
                        session_id: snapshot.session_id.clone(),
                        projection_id: snapshot.projection_id,
                        branch_id: call
                            .branch_id
                            .clone()
                            .unwrap_or_else(|| snapshot.focus.clone()),
                        request_id: request_id.clone(),
                        call_id: call_id.clone(),
                        inherited: call.branch_id.is_some(),
                    });
                }
            }
        }
    }

    pub(super) fn refresh_tool_origins(&mut self) {
        let choices = self.tool_choices.get(&self.tool_scope());
        let tool_detail = self.shown_tool_detail();
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        let mut changed = Vec::new();
        for (index, block) in self.history.iter_mut().enumerate() {
            let Block::ToolGroup(group) = block else {
                continue;
            };
            if !group.awaiting_origins {
                continue;
            }
            let Some(source) = snapshot
                .rows
                .iter()
                .position(|row| row.row_id == group.source)
            else {
                continue;
            };
            let rows = group_rows(&snapshot.rows, source);
            if rows
                .iter()
                .filter(|row| {
                    row.tool_lookup_done || row.tool_name.is_some() && row.tool_input.is_some()
                })
                .count()
                != group.known_origins
            {
                *group = if self.fullscreen {
                    project_fullscreen_group(&rows, tool_detail, choices)
                } else {
                    project_group(&rows, group.detail)
                };
                changed.push(index + self.dropped);
            }
        }
        if !changed.is_empty() {
            for index in changed {
                self.mark_rewritten(index);
            }
            self.request_reflow();
        }
    }

    pub(super) fn release_compaction_details(&mut self) {
        if let Some((projection_id, _)) = self.compaction_targets.take() {
            self.host.send(Command::CompactionDetails {
                projection_id,
                targets: Default::default(),
            });
        }
        for block in &mut self.history {
            if let Block::Compaction {
                target,
                detail: Some(detail),
                text,
                ..
            } = block
            {
                *target = None;
                *text = "".into();
                detail.state = crate::model::view::CompactionDetailState::Failed(
                    "This attachment is no longer open".into(),
                );
            }
        }
    }

    pub(super) fn refresh_compactions(&mut self) {
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        let mut changed = Vec::new();
        for (index, block) in self.history.iter_mut().enumerate() {
            let Block::Compaction {
                target: Some(target),
                text,
                detail,
                expanded,
                ..
            } = block
            else {
                continue;
            };
            let view = if target.session_id == snapshot.session_id {
                snapshot
                    .rows
                    .iter()
                    .find(|row| {
                        target.inherited == row.branch_id.is_some()
                            && target.branch_id
                                == row.branch_id.as_deref().unwrap_or(&snapshot.focus)
                            && row.compaction.as_ref().is_some_and(|view| {
                                view.detail.as_ref().is_some_and(|at| {
                                    at.event_id == target.event_id && at.sequence == target.sequence
                                })
                            })
                    })
                    .and_then(|row| row.compaction.as_ref())
            } else {
                None
            };
            let Some(view) = view else { continue };
            if *detail != view.detail || (*expanded && !std::sync::Arc::ptr_eq(text, &view.text)) {
                *detail = view.detail.clone();
                if *expanded {
                    *text = view.text.clone();
                }
                changed.push(self.dropped + index);
            }
        }
        if !changed.is_empty() {
            for index in changed {
                self.mark_rewritten(index);
            }
            self.request_reflow();
        }
    }

    pub(super) fn queue_notification(&mut self, was_running: bool) {
        use crate::ui::notify::Event;
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        let pending = snapshot
            .approvals
            .iter()
            .find(|a| {
                !self
                    .answered
                    .contains(&(a.branch_id.clone(), a.request_id.clone()))
            })
            .map(|a| (a.request_id.clone(), Event::Permission(a.tool_name.clone())))
            .or_else(|| {
                snapshot.questions.first().map(|q| {
                    (
                        format!("question:{}:{}", q.request_id, q.call_id),
                        Event::Question,
                    )
                })
            });
        let raised = pending
            .as_ref()
            .filter(|(id, _)| self.notified_request.as_ref() != Some(id))
            .map(|(_, event)| event.clone());
        self.notified_request = pending.map(|(id, _)| id);
        let finished = was_running && !self.running();
        let event = raised.or(finished.then_some(Event::Complete));
        if let (true, Some(event)) = (self.notify, event) {
            self.notifications.push(event);
        }
    }

    pub(super) fn queue_background_notifications(&mut self) {
        use crate::ui::notify::Event;
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        let ended: Vec<(String, String, TaskOutcome)> = snapshot
            .tasks
            .iter()
            .filter_map(|task| {
                let finish = task.finished.as_ref()?;
                (!finish.replayed).then(|| {
                    (
                        task.id.clone(),
                        crate::sanitize::safe(&task.label),
                        finish.outcome,
                    )
                })
            })
            .collect();
        for (id, label, outcome) in ended {
            if !self.notified_tasks.insert(id) {
                continue;
            }
            if self.notify {
                self.notifications
                    .push(Event::BackgroundFinished { label, outcome });
            }
        }
    }
}
